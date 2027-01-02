//! Objects for the bookmarks, page labels, named destinations and information of a document.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use hlx_scene::{
    AssociatedFileRelationship, AttachedFile, BookmarkAction, ContentHash, DocumentProperties,
    DocumentScene, LinkTarget, OutlineItem, PageLabelStyle,
};
use miniz_oxide::deflate::compress_to_vec_zlib;
use pdf_writer::{Chunk, Dict, Filter, Finish, Name, Null, Obj, Ref, Settings, Str, TextStr};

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

/// Embedded files in one leaf node of the `/EmbeddedFiles` name tree.
const EMBEDDED_FILES_PER_NODE: usize = 16;

/// Deterministic zlib compression level for embedded file streams.
const ZLIB_LEVEL: u8 = 6;

/// Texts of the information dictionary, as they are written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct InfoTexts {
    pub(crate) entries: Vec<(Cow<'static, str>, String)>,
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
        texts.push("CreationDate", info.creation_date.as_deref());
        texts.push("ModDate", info.mod_date.as_deref());
        let custom_producer = info
            .producer
            .as_deref()
            .map(clean_text)
            .filter(|s| !s.is_empty());
        if let Some(producer) = custom_producer {
            texts.entries.push((Cow::Borrowed("Producer"), producer));
        } else if !texts.entries.is_empty() || !info.custom_info.is_empty() {
            texts.push("Producer", Some("hotlatex"));
        }
        for (key, value) in &info.custom_info {
            texts.push_custom(key, value);
        }
        texts
    }

    /// Merges document-level producer, PDF dates, and custom `/Info` entries into an existing
    /// [`InfoTexts`] (used by clean export without overwriting explicit config metadata).
    pub(crate) fn extend_from_document(&mut self, properties: &DocumentProperties) {
        let info = &properties.info;
        if let Some(producer) = info
            .producer
            .as_deref()
            .map(clean_text)
            .filter(|s| !s.is_empty())
        {
            if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| k == "Producer") {
                *existing = producer;
            } else {
                self.entries.push((Cow::Borrowed("Producer"), producer));
            }
        }
        if !self.contains_key("CreationDate") {
            self.push("CreationDate", info.creation_date.as_deref());
        }
        if !self.contains_key("ModDate") {
            self.push("ModDate", info.mod_date.as_deref());
        }
        for (key, value) in &info.custom_info {
            self.push_custom(key, value);
        }
    }

    pub(crate) fn push(&mut self, key: &'static str, text: Option<&str>) {
        let text = clean_text(text.unwrap_or_default());
        if !text.is_empty() {
            self.entries.push((Cow::Borrowed(key), text));
        }
    }

    pub(crate) fn push_custom(&mut self, key: &str, text: &str) {
        let key = clean_text(key);
        let value = clean_text(text);
        if key.is_empty() || value.is_empty() || self.contains_key(&key) {
            return;
        }
        self.entries.push((Cow::Owned(key), value));
    }

    fn contains_key(&self, key: &str) -> bool {
        self.entries.iter().any(|(k, _)| k == key)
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
    embedded_files: Option<Ref>,
    embedded_file_nodes: Vec<Ref>,
    embedded_file_specs: Vec<Ref>,
    embedded_file_streams: Vec<Ref>,
    associated_files: Option<Ref>,
}

/// References from the document catalog.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CatalogLinks {
    outlines: Option<Ref>,
    show_outline: bool,
    page_labels: Option<Ref>,
    dests: Option<Ref>,
    embedded_files: Option<Ref>,
    associated_files: Option<Ref>,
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
        if self.dests.is_some() || self.embedded_files.is_some() {
            let mut names = catalog.insert(Name(b"Names")).dict();
            if let Some(dests) = self.dests {
                names.pair(Name(b"Dests"), dests);
            }
            if let Some(embedded) = self.embedded_files {
                names.pair(Name(b"EmbeddedFiles"), embedded);
            }
        }
        if let Some(af) = self.associated_files {
            catalog.pair(Name(b"AF"), af);
        }
    }
}

/// Serialized properties of a document.
#[derive(Default)]
pub(crate) struct PropertyObjects {
    pub(crate) info: Option<Ref>,
    pub(crate) catalog: CatalogLinks,
    /// Every object, including the one of `info` and embedded file streams.
    pub(crate) objects: Vec<(Ref, Chunk)>,
    /// Object IDs in [`Self::objects`] that are PDF stream objects and must not be placed inside
    /// `/Type /ObjStm` object streams during compaction.
    pub(crate) stream_ids: BTreeSet<i32>,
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
        Self::build_with_struct_dests(doc, tree, info, refs, alloc, None)
    }

    /// Writes the properties of `doc`, optionally emitting PDF 2.0 `/SD` structure destinations
    /// on internal outline links when `struct_dests` maps each page index to a `/StructElem` ref.
    pub(crate) fn build_with_struct_dests(
        doc: &DocumentScene,
        tree: &BalancedPageTree,
        info: &InfoTexts,
        refs: &mut PropertyRefs,
        alloc: &mut ObjIdAllocator,
        struct_dests: Option<&[Ref]>,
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
            struct_dests,
        };
        out.write_outline(&places, refs, alloc)?;
        out.write_page_labels(doc, refs, alloc)?;
        out.write_dests(&places, refs, alloc)?;
        out.write_embedded_files(doc, refs, alloc)?;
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
                if let Some(action) = &item.action {
                    write_bookmark_action(dict, action, properties, places);
                } else {
                    write_link_target(dict, item.target.as_ref(), properties, places);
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

    fn write_embedded_files(
        &mut self,
        doc: &DocumentScene,
        refs: &mut PropertyRefs,
        alloc: &mut ObjIdAllocator,
    ) -> Result<(), PdfError> {
        let files: BTreeMap<String, &AttachedFile> = doc
            .properties
            .attachments
            .iter()
            .filter_map(|file| {
                let name = clean_text(&file.name);
                if name.is_empty() {
                    None
                } else {
                    Some((name, file))
                }
            })
            .collect();
        if files.is_empty() {
            return Ok(());
        }

        let entries: Vec<(String, &AttachedFile)> = files.into_iter().collect();
        while refs.embedded_file_streams.len() < entries.len() {
            refs.embedded_file_streams.push(alloc.alloc()?);
        }
        while refs.embedded_file_specs.len() < entries.len() {
            refs.embedded_file_specs.push(alloc.alloc()?);
        }

        let mut spec_refs: Vec<(&str, Ref)> = Vec::with_capacity(entries.len());
        for (idx, (name, file)) in entries.iter().enumerate() {
            let stream_ref = refs.embedded_file_streams[idx];
            let spec_ref = refs.embedded_file_specs[idx];

            // Emit the compressed embedded file stream object.
            let compressed = compress_to_vec_zlib(&file.bytes, ZLIB_LEVEL);
            let mut stream_chunk = Chunk::with_settings(Settings { pretty: false });
            let mut stream = stream_chunk.stream(stream_ref, &compressed);
            stream.pair(Name(b"Type"), Name(b"EmbeddedFile"));
            stream.filter(Filter::FlateDecode);
            if let Some(mime) = file
                .mime_type
                .as_deref()
                .map(clean_text)
                .filter(|s| !s.is_empty())
            {
                stream.pair(Name(b"Subtype"), Name(mime.as_bytes()));
            }
            let size = i32::try_from(file.bytes.len()).unwrap_or(i32::MAX);
            stream
                .insert(Name(b"Params"))
                .dict()
                .pair(Name(b"Size"), size);
            stream.finish();
            self.stream_ids.insert(stream_ref.get());
            self.objects.push((stream_ref, stream_chunk));

            // Emit the FileSpec dictionary referencing the stream and PDF/A-4F /AFRelationship.
            let description = file
                .description
                .as_deref()
                .map(clean_text)
                .filter(|s| !s.is_empty());
            let rel = af_relationship_name(file.pdfa_relationship);
            self.dict(spec_ref, |dict| {
                dict.pair(Name(b"Type"), Name(b"Filespec"));
                dict.pair(Name(b"F"), Str(name.as_bytes()));
                dict.pair(Name(b"UF"), TextStr(name));
                if let Some(desc) = &description {
                    dict.pair(Name(b"Desc"), TextStr(desc));
                }
                let mut ef = dict.insert(Name(b"EF")).dict();
                ef.pair(Name(b"F"), stream_ref);
                ef.pair(Name(b"UF"), stream_ref);
                ef.finish();
                dict.pair(Name(b"AFRelationship"), Name(rel));
            });

            spec_refs.push((name.as_str(), spec_ref));
        }

        // Emit the /EmbeddedFiles name tree.
        let root = reserve(&mut refs.embedded_files, alloc)?;
        let nodes = spec_refs.chunks(EMBEDDED_FILES_PER_NODE);
        while refs.embedded_file_nodes.len() < nodes.len() {
            refs.embedded_file_nodes.push(alloc.alloc()?);
        }
        let node_ids = refs.embedded_file_nodes.iter().copied().take(nodes.len());
        self.dict(root, |dict| {
            dict.insert(Name(b"Kids")).array().items(node_ids.clone());
        });
        for (id, node) in node_ids.zip(nodes) {
            self.dict(id, |dict| {
                if let ([(first, _), ..], [.., (last, _)]) = (node, node) {
                    let mut limits = dict.insert(Name(b"Limits")).array();
                    limits.item(Str(first.as_bytes()));
                    limits.item(Str(last.as_bytes()));
                }
                let mut names = dict.insert(Name(b"Names")).array();
                for (name, spec_ref) in node {
                    names.item(Str(name.as_bytes()));
                    names.item(*spec_ref);
                }
            });
        }

        // Emit the indirect catalog /AF array (required by PDF/A-4F).
        let af_ref = reserve(&mut refs.associated_files, alloc)?;
        let mut af_chunk = Chunk::with_settings(Settings { pretty: false });
        af_chunk
            .indirect(af_ref)
            .array()
            .items(spec_refs.iter().map(|(_, spec_ref)| *spec_ref));
        self.objects.push((af_ref, af_chunk));

        self.catalog.embedded_files = Some(root);
        self.catalog.associated_files = Some(af_ref);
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
    struct_dests: Option<&'a [Ref]>,
}

/// A page and the distance from its bottom, plus an optional PDF 2.0 structure destination ref.
#[derive(Clone, Copy)]
struct Place {
    page: Ref,
    top: f32,
    struct_ref: Option<Ref>,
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
            struct_ref: self.struct_dests.and_then(|s| s.get(index).copied()),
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

    fn write_struct_dest(self, obj: Obj<'_>, struct_ref: Ref) {
        let mut dest = obj.array();
        dest.item(struct_ref);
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

fn write_place_dest(dict: &mut Dict<'_>, place: Place) {
    if let Some(struct_ref) = place.struct_ref {
        let mut action = dict.insert(Name(b"A")).dict();
        action.pair(Name(b"S"), Name(b"GoTo"));
        place.write(action.insert(Name(b"D")));
        place.write_struct_dest(action.insert(Name(b"SD")), struct_ref);
    } else {
        place.write(dict.insert(Name(b"Dest")));
    }
}

fn write_link_target(
    dict: &mut Dict<'_>,
    target: Option<&LinkTarget>,
    properties: &DocumentProperties,
    places: &Places<'_>,
) {
    match target {
        Some(LinkTarget::ExternalUri(uri)) => {
            let mut action = dict.insert(Name(b"A")).dict();
            action.pair(Name(b"S"), Name(b"URI"));
            action.pair(Name(b"URI"), Str(uri.as_bytes()));
        }
        Some(LinkTarget::InternalPage { page, y_pt }) => {
            if let Some(place) = places.find(*page, *y_pt) {
                write_place_dest(dict, place);
            }
        }
        Some(LinkTarget::NamedDest(name)) => {
            let place = properties.destinations.get(name);
            if let Some(place) = place.and_then(|&(page, y)| places.find(page, y)) {
                write_place_dest(dict, place);
            }
        }
        None => {}
    }
}

fn write_bookmark_action(
    dict: &mut Dict<'_>,
    action: &BookmarkAction,
    properties: &DocumentProperties,
    places: &Places<'_>,
) {
    match action {
        BookmarkAction::Destination(target) => {
            write_link_target(dict, Some(target), properties, places);
        }
        BookmarkAction::Uri(uri) => {
            let mut act = dict.insert(Name(b"A")).dict();
            act.pair(Name(b"S"), Name(b"URI"));
            act.pair(Name(b"URI"), Str(uri.as_bytes()));
        }
        BookmarkAction::GoToR {
            file,
            destination,
            new_window,
        } => {
            let file = clean_text(file);
            if file.is_empty() {
                return;
            }
            let mut act = dict.insert(Name(b"A")).dict();
            act.pair(Name(b"S"), Name(b"GoToR"));
            write_filespec_ref_dict(&mut act, &file);
            if let Some(dest) = destination
                .as_deref()
                .map(clean_text)
                .filter(|s| !s.is_empty())
            {
                act.pair(Name(b"D"), Str(dest.as_bytes()));
            }
            if let Some(nw) = new_window {
                act.pair(Name(b"NewWindow"), *nw);
            }
        }
        BookmarkAction::Launch { file, new_window } => {
            let file = clean_text(file);
            if file.is_empty() {
                return;
            }
            let mut act = dict.insert(Name(b"A")).dict();
            act.pair(Name(b"S"), Name(b"Launch"));
            write_filespec_ref_dict(&mut act, &file);
            if let Some(nw) = new_window {
                act.pair(Name(b"NewWindow"), *nw);
            }
        }
        BookmarkAction::Named(name) => {
            let clean = clean_text(name);
            if !clean.is_empty() {
                let mut act = dict.insert(Name(b"A")).dict();
                act.pair(Name(b"S"), Name(b"Named"));
                act.pair(Name(b"N"), Name(clean.as_bytes()));
            }
        }
    }
}

fn write_filespec_ref_dict(action: &mut Dict<'_>, file: &str) {
    let mut fspec = action.insert(Name(b"F")).dict();
    fspec.pair(Name(b"Type"), Name(b"Filespec"));
    fspec.pair(Name(b"F"), Str(file.as_bytes()));
    fspec.pair(Name(b"UF"), TextStr(file));
}

fn af_relationship_name(rel: AssociatedFileRelationship) -> &'static [u8] {
    match rel {
        AssociatedFileRelationship::Source => b"Source",
        AssociatedFileRelationship::Data => b"Data",
        AssociatedFileRelationship::Alternative => b"Alternative",
        AssociatedFileRelationship::Supplement => b"Supplement",
        AssociatedFileRelationship::EncryptedPayload => b"EncryptedPayload",
        AssociatedFileRelationship::FormData => b"FormData",
        AssociatedFileRelationship::Schema => b"Schema",
        AssociatedFileRelationship::Unspecified => b"Unspecified",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compactor::compact_export;
    use crate::export::{ExportConfig, ExportProfile};
    use hlx_scene::{PageScene, ResourceRegistry, Size};

    fn single_page_doc(properties: DocumentProperties) -> DocumentScene {
        let resources = ResourceRegistry::new();
        let size = Size::new(200.0, 300.0).unwrap();
        let page = PageScene::new(0, size, Vec::new(), &resources).unwrap();
        let mut doc = DocumentScene::new(vec![page], resources).unwrap();
        doc.properties = properties;
        doc
    }

    fn all_objects_text(objects: &[(Ref, Chunk)]) -> String {
        objects
            .iter()
            .map(|(_, chunk)| String::from_utf8_lossy(chunk.as_bytes()).into_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn info_texts_handles_producer_dates_and_sorted_custom_entries() {
        let mut props = DocumentProperties::default();
        props.info.title = Some("Spec".into());
        props.info.producer = Some("CustomProducer/1.0".into());
        props.info.creation_date = Some("D:20260101000000Z".into());
        props.info.mod_date = Some("D:20260102000000Z".into());
        props
            .info
            .custom_info
            .insert("ZCustom".into(), "z-val".into());
        props
            .info
            .custom_info
            .insert("ACustom".into(), "a-val".into());
        // Duplicate of a standard key must not produce a second entry.
        props
            .info
            .custom_info
            .insert("Title".into(), "ignored-dup".into());
        // Empty value is skipped.
        props.info.custom_info.insert("Empty".into(), "   ".into());

        let texts = InfoTexts::of_document(&props);
        let pairs: Vec<(&str, &str)> = texts
            .entries
            .iter()
            .map(|(k, v)| (k.as_ref(), v.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("Title", "Spec"),
                ("CreationDate", "D:20260101000000Z"),
                ("ModDate", "D:20260102000000Z"),
                ("Producer", "CustomProducer/1.0"),
                ("ACustom", "a-val"),
                ("ZCustom", "z-val"),
            ]
        );
    }

    #[test]
    fn info_texts_extend_overrides_producer_and_preserves_existing_dates() {
        let mut info = InfoTexts::default();
        info.push("Producer", Some("hotlatex"));
        info.push("CreationDate", Some("D:20250101000000Z"));

        let mut props = DocumentProperties::default();
        props.info.producer = Some("LaTeX-Custom".into());
        props.info.creation_date = Some("D:20260101000000Z".into());
        props.info.mod_date = Some("D:20260201000000Z".into());
        props
            .info
            .custom_info
            .insert("DOI".into(), "10.1234/test".into());

        info.extend_from_document(&props);
        let pairs: Vec<(&str, &str)> = info
            .entries
            .iter()
            .map(|(k, v)| (k.as_ref(), v.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("Producer", "LaTeX-Custom"),
                ("CreationDate", "D:20250101000000Z"),
                ("ModDate", "D:20260201000000Z"),
                ("DOI", "10.1234/test"),
            ]
        );
    }

    #[test]
    fn embedded_files_emit_stream_filespec_nametree_and_af_array() {
        let mut props = DocumentProperties::default();
        props.destinations.insert("intro".into(), (0, 20.0));
        props.attachments.push(AttachedFile {
            name: "z.txt".into(),
            description: Some("Notes".into()),
            mime_type: Some("text/plain".into()),
            bytes: b"hello world".to_vec(),
            pdfa_relationship: AssociatedFileRelationship::Supplement,
        });
        props.attachments.push(AttachedFile {
            name: "a.json".into(),
            description: None,
            mime_type: Some("application/json".into()),
            bytes: br#"{"k":1}"#.to_vec(),
            pdfa_relationship: AssociatedFileRelationship::Data,
        });

        let doc = single_page_doc(props);
        let mut alloc = ObjIdAllocator::new();
        let tree = BalancedPageTree::build_initial(1, &mut alloc).unwrap();
        let mut refs = PropertyRefs::default();
        let built =
            PropertyObjects::build(&doc, &tree, &InfoTexts::default(), &mut refs, &mut alloc)
                .unwrap();

        assert!(built.catalog.embedded_files.is_some());
        assert!(built.catalog.associated_files.is_some());
        assert!(built.catalog.dests.is_some());
        // Exactly two embedded file stream objects.
        assert_eq!(built.stream_ids.len(), 2);

        let all = all_objects_text(&built.objects);
        assert!(all.contains("/Type/EmbeddedFile"), "got: {all}");
        assert!(all.contains("/Filter/FlateDecode"), "got: {all}");
        assert!(all.contains("/Subtype/text#2Fplain"), "got: {all}");
        assert!(all.contains("/Subtype/application#2Fjson"), "got: {all}");
        assert!(all.contains("/Params<</Size 11>>"), "got: {all}");
        assert!(all.contains("/Params<</Size 7>>"), "got: {all}");
        assert!(all.contains("/Type/Filespec"), "got: {all}");
        assert!(all.contains("/Desc(Notes)"), "got: {all}");
        assert!(all.contains("/AFRelationship/Supplement"), "got: {all}");
        assert!(all.contains("/AFRelationship/Data"), "got: {all}");
        // Name tree limits are sorted ("a.json" before "z.txt").
        assert!(all.contains("/Limits[(a.json)(z.txt)]"), "got: {all}");

        // CatalogLinks writes both /Dests and /EmbeddedFiles in one /Names dict plus /AF.
        let mut chunk = Chunk::with_settings(Settings { pretty: false });
        let mut catalog = chunk.indirect(Ref::new(999)).dict();
        built.catalog.write_into(&mut catalog);
        catalog.finish();
        let cat_str = String::from_utf8_lossy(chunk.as_bytes());
        assert_eq!(cat_str.matches("/Names").count(), 1, "got: {cat_str}");
        assert!(cat_str.contains("/Dests"), "got: {cat_str}");
        assert!(cat_str.contains("/EmbeddedFiles"), "got: {cat_str}");
        assert!(cat_str.contains("/AF "), "got: {cat_str}");
    }

    #[test]
    fn af_relationship_names_cover_all_variants() {
        let cases = [
            (AssociatedFileRelationship::Source, b"Source".as_slice()),
            (AssociatedFileRelationship::Data, b"Data".as_slice()),
            (
                AssociatedFileRelationship::Alternative,
                b"Alternative".as_slice(),
            ),
            (
                AssociatedFileRelationship::Supplement,
                b"Supplement".as_slice(),
            ),
            (
                AssociatedFileRelationship::EncryptedPayload,
                b"EncryptedPayload".as_slice(),
            ),
            (AssociatedFileRelationship::FormData, b"FormData".as_slice()),
            (AssociatedFileRelationship::Schema, b"Schema".as_slice()),
            (
                AssociatedFileRelationship::Unspecified,
                b"Unspecified".as_slice(),
            ),
        ];
        for (variant, expected) in cases {
            assert_eq!(af_relationship_name(variant), expected);
        }
    }

    #[test]
    fn bookmark_actions_emit_expected_action_dicts_and_override_target() {
        let mut props = DocumentProperties::default();
        props.outline.push(OutlineItem {
            title: "Remote".into(),
            target: Some(LinkTarget::ExternalUri("https://ignored.example".into())),
            action: Some(BookmarkAction::GoToR {
                file: "companion.pdf".into(),
                destination: Some("ch1".into()),
                new_window: Some(true),
            }),
            ..OutlineItem::default()
        });
        props.outline.push(OutlineItem {
            title: "Launch".into(),
            action: Some(BookmarkAction::Launch {
                file: "script.sh".into(),
                new_window: Some(false),
            }),
            ..OutlineItem::default()
        });
        props.outline.push(OutlineItem {
            title: "Next".into(),
            action: Some(BookmarkAction::Named("NextPage".into())),
            ..OutlineItem::default()
        });
        props.outline.push(OutlineItem {
            title: "Link".into(),
            action: Some(BookmarkAction::Uri("https://example.org".into())),
            ..OutlineItem::default()
        });

        let doc = single_page_doc(props);
        let mut alloc = ObjIdAllocator::new();
        let tree = BalancedPageTree::build_initial(1, &mut alloc).unwrap();
        let mut refs = PropertyRefs::default();
        let built =
            PropertyObjects::build(&doc, &tree, &InfoTexts::default(), &mut refs, &mut alloc)
                .unwrap();

        let all = all_objects_text(&built.objects);
        assert!(all.contains("/S/GoToR"), "got: {all}");
        assert!(all.contains("/F(companion.pdf)"), "got: {all}");
        assert!(all.contains("/D(ch1)"), "got: {all}");
        assert!(all.contains("/NewWindow true"), "got: {all}");
        assert!(!all.contains("ignored.example"), "got: {all}");
        assert!(all.contains("/S/Launch"), "got: {all}");
        assert!(all.contains("/F(script.sh)"), "got: {all}");
        assert!(all.contains("/NewWindow false"), "got: {all}");
        assert!(all.contains("/S/Named"), "got: {all}");
        assert!(all.contains("/N/NextPage"), "got: {all}");
        assert!(all.contains("/S/URI"), "got: {all}");
        assert!(all.contains("/URI(https://example.org)"), "got: {all}");
    }

    #[test]
    fn compact_export_supports_attachments_and_pdfa4_af_rules_deterministically() {
        let mut props = DocumentProperties::default();
        props.info.title = Some("Archival Report".into());
        props.info.producer = Some("CustomProd".into());
        props
            .info
            .custom_info
            .insert("CustomKey".into(), "CustomVal".into());
        props.attachments.push(AttachedFile {
            name: "source.tex".into(),
            description: Some("Original source".into()),
            mime_type: Some("application/x-tex".into()),
            bytes: b"\\documentclass{article}".to_vec(),
            pdfa_relationship: AssociatedFileRelationship::Source,
        });
        props.outline.push(OutlineItem {
            title: "Next Page".into(),
            action: Some(BookmarkAction::Named("NextPage".into())),
            ..OutlineItem::default()
        });
        let doc = single_page_doc(props);
        let none = BTreeMap::new();

        // Standard PDF 2.0 export is deterministic and emits top-level embedded file stream.
        let std_cfg = ExportConfig {
            profile: ExportProfile::StandardPdf20,
            ..ExportConfig::default()
        };
        let pdf_a = compact_export(&doc, &doc.resources, &none, &none, &std_cfg).unwrap();
        let pdf_b = compact_export(&doc, &doc.resources, &none, &none, &std_cfg).unwrap();
        assert_eq!(pdf_a, pdf_b);
        let std_text = String::from_utf8_lossy(&pdf_a);
        assert!(std_text.contains("/Type/EmbeddedFile"));
        assert!(std_text.contains("/Subtype/application#2Fx-tex"));
        assert!(std_text.contains("/AF "));

        // PDF/A-4 export keeps /AF and /AFRelationship and omits /Info.
        let pdfa_cfg = ExportConfig {
            profile: ExportProfile::PdfA4,
            ..ExportConfig::default()
        };
        let pdfa = compact_export(&doc, &doc.resources, &none, &none, &pdfa_cfg).unwrap();
        let pdfa_text = String::from_utf8_lossy(&pdfa);
        assert!(pdfa_text.contains("/AF "));
        assert!(pdfa_text.contains("/Type/EmbeddedFile"));
        assert!(!pdfa_text.contains("/Info "));
    }
}
