//! Objects for the bookmarks, page labels, named destinations and information of a document.

use std::collections::BTreeMap;

use hlx_scene::{
    ContentHash, DocumentProperties, DocumentScene, LinkTarget, OutlineItem, PageLabelStyle,
};
use pdf_writer::{Chunk, Dict, Finish, Name, Null, Obj, Ref, Settings, Str, TextStr};

use crate::allocator::ObjIdAllocator;
use crate::error::PdfError;
use crate::page_tree::BalancedPageTree;

/// Deepest level of a bookmark; those below it move up to it.
const MAX_OUTLINE_DEPTH: usize = 64;

/// Bookmarks after this many are left out.
const MAX_OUTLINE_ITEMS: usize = 100_000;

/// Named destinations in one node of the name tree. Moving a destination rewrites its node, so
/// small nodes keep the updates of a live file small.
const DESTS_PER_NODE: usize = 16;

/// Texts of the information dictionary, as they are written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InfoTexts {
    pub(crate) entries: Vec<(&'static str, String)>,
}

impl InfoTexts {
    /// The information that the document has about itself.
    pub(crate) fn of_document(properties: &DocumentProperties) -> Self {
        let info = &properties.info;
        let mut texts = Self::default();
        texts.push("Title", info.title.as_deref());
        texts.push("Author", info.author.as_deref());
        texts.push("Subject", info.subject.as_deref());
        texts.push("Keywords", info.keywords.as_deref());
        texts.push("Creator", info.creator.as_deref());
        if !texts.entries.is_empty() {
            texts.push("Producer", Some("hotlatex"));
        }
        texts
    }

    pub(crate) fn push(&mut self, key: &'static str, text: Option<&str>) {
        let text = clean_text(text.unwrap_or_default());
        if !text.is_empty() {
            self.entries.push((key, text));
        }
    }
}

/// Trims `text` and drops the characters that XML, and so XMP metadata, cannot hold.
pub(crate) fn clean_text(text: &str) -> String {
    text.trim()
        .chars()
        .filter(|&c| {
            (c >= ' ' || matches!(c, '\t' | '\n' | '\r')) && !matches!(c, '\u{FFFE}' | '\u{FFFF}')
        })
        .collect()
}

/// Object numbers that a document's properties keep from one revision to the next.
#[derive(Debug, Clone, Default)]
pub(crate) struct PropertyRefs {
    info: Option<Ref>,
    outlines: Option<Ref>,
    items: Vec<Ref>,
    page_labels: Option<Ref>,
    dests: Option<Ref>,
    dest_nodes: Vec<Ref>,
}

/// References from the document catalog.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CatalogLinks {
    outlines: Option<Ref>,
    show_outline: bool,
    page_labels: Option<Ref>,
    dests: Option<Ref>,
}

impl CatalogLinks {
    pub(crate) fn write_into(self, catalog: &mut Dict<'_>) {
        if let Some(outlines) = self.outlines {
            catalog.pair(Name(b"Outlines"), outlines);
            if self.show_outline {
                catalog.pair(Name(b"PageMode"), Name(b"UseOutlines"));
            }
        }
        if let Some(labels) = self.page_labels {
            catalog.pair(Name(b"PageLabels"), labels);
        }
        if let Some(dests) = self.dests {
            catalog
                .insert(Name(b"Names"))
                .dict()
                .pair(Name(b"Dests"), dests);
        }
    }
}

/// Serialized properties of a document.
#[derive(Default)]
pub(crate) struct PropertyObjects {
    pub(crate) info: Option<Ref>,
    pub(crate) catalog: CatalogLinks,
    /// Every object, including the one of `info`.
    pub(crate) objects: Vec<(Ref, Chunk)>,
}

impl PropertyObjects {
    /// Writes the properties of `doc`, whose pages are those of `tree`.
    pub(crate) fn build(
        doc: &DocumentScene,
        tree: &BalancedPageTree,
        info: &InfoTexts,
        refs: &mut PropertyRefs,
        alloc: &mut ObjIdAllocator,
    ) -> Result<Self, PdfError> {
        let mut out = Self::default();
        if !info.entries.is_empty() {
            let id = reserve(&mut refs.info, alloc)?;
            out.info = Some(id);
            out.dict(id, |dict| {
                for (key, text) in &info.entries {
                    dict.pair(Name(key.as_bytes()), TextStr(text));
                }
            });
        }
        let places = Places {
            doc,
            page_refs: tree.leaves().into_iter().map(|l| l.obj_ref).collect(),
        };
        out.write_outline(&places, refs, alloc)?;
        out.write_page_labels(doc, refs, alloc)?;
        out.write_dests(&places, refs, alloc)?;
        Ok(out)
    }

    /// Hash of every object, by which the next revision knows what changed.
    pub(crate) fn hashes(&self) -> BTreeMap<i32, ContentHash> {
        self.objects
            .iter()
            .map(|(id, chunk)| (id.get(), ContentHash::hash_bytes(chunk.as_bytes())))
            .collect()
    }

    fn dict(&mut self, id: Ref, write: impl FnOnce(&mut Dict<'_>)) {
        let mut chunk = Chunk::with_settings(Settings { pretty: false });
        let mut dict = chunk.indirect(id).dict();
        write(&mut dict);
        dict.finish();
        self.objects.push((id, chunk));
    }

    fn write_outline(
        &mut self,
        places: &Places<'_>,
        refs: &mut PropertyRefs,
        alloc: &mut ObjIdAllocator,
    ) -> Result<(), PdfError> {
        let properties = &places.doc.properties;
        let items = &properties.outline[..properties.outline.len().min(MAX_OUTLINE_ITEMS)];
        if items.is_empty() {
            return Ok(());
        }
        let root = reserve(&mut refs.outlines, alloc)?;
        while refs.items.len() < items.len() {
            refs.items.push(alloc.alloc()?);
        }
        let ids = &refs.items;
        let (nodes, top) = link_outline(items);

        self.catalog.outlines = Some(root);
        self.catalog.show_outline = properties.show_outline;
        self.dict(root, |dict| {
            dict.pair(Name(b"Type"), Name(b"Outlines"));
            write_family(dict, &top, true, ids);
        });
        for (index, (item, node)) in items.iter().zip(&nodes).enumerate() {
            self.dict(ids[index], |dict| {
                dict.pair(Name(b"Title"), TextStr(&clean_text(&item.title)));
                dict.pair(Name(b"Parent"), node.parent.map_or(root, |i| ids[i]));
                if let Some(previous) = node.previous {
                    dict.pair(Name(b"Prev"), ids[previous]);
                }
                if let Some(next) = node.next {
                    dict.pair(Name(b"Next"), ids[next]);
                }
                write_family(dict, node, item.open, ids);
                match &item.target {
                    Some(LinkTarget::ExternalUri(uri)) => {
                        let mut action = dict.insert(Name(b"A")).dict();
                        action.pair(Name(b"S"), Name(b"URI"));
                        action.pair(Name(b"URI"), Str(uri.as_bytes()));
                    }
                    Some(LinkTarget::InternalPage { page, y_pt }) => {
                        if let Some(place) = places.find(*page, *y_pt) {
                            place.write(dict.insert(Name(b"Dest")));
                        }
                    }
                    Some(LinkTarget::NamedDest(name)) => {
                        let place = properties.destinations.get(name);
                        if let Some(place) = place.and_then(|&(page, y)| places.find(page, y)) {
                            place.write(dict.insert(Name(b"Dest")));
                        }
                    }
                    None => {}
                }
                if let Some(color) = item.color {
                    let unit = |v: f32| if v > 0.0 { v.min(1.0) } else { 0.0 };
                    dict.insert(Name(b"C")).array().items(color.map(unit));
                }
                let style = i32::from(item.italic) | i32::from(item.bold) << 1;
                if style != 0 {
                    dict.pair(Name(b"F"), style);
                }
            });
        }
        Ok(())
    }

    fn write_page_labels(
        &mut self,
        doc: &DocumentScene,
        refs: &mut PropertyRefs,
        alloc: &mut ObjIdAllocator,
    ) -> Result<(), PdfError> {
        let labels: BTreeMap<i32, _> = doc
            .properties
            .page_labels
            .iter()
            .filter(|label| (label.first_page as usize) < doc.pages.len())
            .filter_map(|label| Some((i32::try_from(label.first_page).ok()?, label)))
            .collect();
        if labels.is_empty() {
            return Ok(());
        }
        let id = reserve(&mut refs.page_labels, alloc)?;
        self.catalog.page_labels = Some(id);
        self.dict(id, |dict| {
            let mut numbers = dict.insert(Name(b"Nums")).array();
            // The first page must have a label.
            if !labels.contains_key(&0) {
                numbers.item(0);
                numbers.push().dict().pair(Name(b"S"), Name(b"D"));
            }
            for (page, label) in labels {
                numbers.item(page);
                let mut entry = numbers.push().dict();
                if let Some(style) = label.style {
                    let name: &[u8] = match style {
                        PageLabelStyle::Decimal => b"D",
                        PageLabelStyle::UpperRoman => b"R",
                        PageLabelStyle::LowerRoman => b"r",
                        PageLabelStyle::UpperLetters => b"A",
                        PageLabelStyle::LowerLetters => b"a",
                    };
                    entry.pair(Name(b"S"), Name(name));
                }
                if !label.prefix.is_empty() {
                    entry.pair(Name(b"P"), TextStr(&label.prefix));
                }
                if label.start > 1 {
                    let start = i32::try_from(label.start).unwrap_or(i32::MAX);
                    entry.pair(Name(b"St"), start);
                }
            }
        });
        Ok(())
    }

    fn write_dests(
        &mut self,
        places: &Places<'_>,
        refs: &mut PropertyRefs,
        alloc: &mut ObjIdAllocator,
    ) -> Result<(), PdfError> {
        let dests: Vec<(&str, Place)> = places
            .doc
            .properties
            .destinations
            .iter()
            .filter_map(|(name, &(page, y))| Some((name.as_str(), places.find(page, y)?)))
            .collect();
        if dests.is_empty() {
            return Ok(());
        }
        let root = reserve(&mut refs.dests, alloc)?;
        let nodes = dests.chunks(DESTS_PER_NODE);
        while refs.dest_nodes.len() < nodes.len() {
            refs.dest_nodes.push(alloc.alloc()?);
        }
        self.catalog.dests = Some(root);
        let ids = refs.dest_nodes.iter().copied().take(nodes.len());
        self.dict(root, |dict| {
            dict.insert(Name(b"Kids")).array().items(ids.clone());
        });
        for (id, node) in ids.zip(nodes) {
            self.dict(id, |dict| {
                if let ([(first, _), ..], [.., (last, _)]) = (node, node) {
                    let mut limits = dict.insert(Name(b"Limits")).array();
                    limits.item(Str(first.as_bytes()));
                    limits.item(Str(last.as_bytes()));
                }
                let mut names = dict.insert(Name(b"Names")).array();
                for (name, place) in node {
                    names.item(Str(name.as_bytes()));
                    place.write(names.push());
                }
            });
        }
        Ok(())
    }
}

fn reserve(slot: &mut Option<Ref>, alloc: &mut ObjIdAllocator) -> Result<Ref, PdfError> {
    if let Some(id) = *slot {
        return Ok(id);
    }
    let id = alloc.alloc()?;
    *slot = Some(id);
    Ok(id)
}

struct Places<'a> {
    doc: &'a DocumentScene,
    page_refs: Vec<Ref>,
}

/// A page and the distance from its bottom.
#[derive(Clone, Copy)]
struct Place {
    page: Ref,
    top: f32,
}

impl Places<'_> {
    fn find(&self, page: u32, y_pt: f64) -> Option<Place> {
        let index = page as usize;
        let height = self.doc.pages.get(index)?.size.height;
        let top = (height - y_pt) as f32;
        Some(Place {
            page: *self.page_refs.get(index)?,
            // Also turns -0.0 and NaN into 0.
            top: if top > 0.0 && top.is_finite() {
                top
            } else {
                0.0
            },
        })
    }
}

impl Place {
    fn write(self, obj: Obj<'_>) {
        let mut dest = obj.array();
        dest.item(self.page);
        dest.item(Name(b"XYZ"));
        dest.item(Null);
        dest.item(self.top);
        dest.item(Null);
    }
}

/// Neighbours of a bookmark, as indices.
#[derive(Debug, Clone, Default)]
struct OutlineNode {
    parent: Option<usize>,
    previous: Option<usize>,
    next: Option<usize>,
    first: Option<usize>,
    last: Option<usize>,
    /// Bookmarks that are shown below this one when it is open.
    visible: i32,
}

/// Returns the nodes of `items`, and the root above them.
fn link_outline(items: &[OutlineItem]) -> (Vec<OutlineNode>, OutlineNode) {
    let mut nodes: Vec<OutlineNode> = Vec::with_capacity(items.len());
    let mut root = OutlineNode::default();
    // The last bookmark and those above it.
    let mut path: Vec<usize> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        path.truncate((item.level as usize).min(MAX_OUTLINE_DEPTH - 1));
        let parent = path.last().copied();
        let above = parent.map_or(&mut root, |parent| &mut nodes[parent]);
        let previous = above.last.replace(index);
        above.first.get_or_insert(index);
        if let Some(previous) = previous {
            nodes[previous].next = Some(index);
        }
        nodes.push(OutlineNode {
            parent,
            previous,
            ..OutlineNode::default()
        });
        path.push(index);
    }
    for index in (0..items.len()).rev() {
        let shown = 1 + if items[index].open {
            nodes[index].visible
        } else {
            0
        };
        match nodes[index].parent {
            Some(parent) => nodes[parent].visible += shown,
            None => root.visible += shown,
        }
    }
    (nodes, root)
}

fn write_family(dict: &mut Dict<'_>, node: &OutlineNode, open: bool, ids: &[Ref]) {
    if let (Some(first), Some(last)) = (node.first, node.last) {
        dict.pair(Name(b"First"), ids[first]);
        dict.pair(Name(b"Last"), ids[last]);
        let count = if open { node.visible } else { -node.visible };
        dict.pair(Name(b"Count"), count);
    }
}
