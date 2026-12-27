//! Imports the first page of an existing PDF file as a self-contained Form XObject.
//!
//! The page content stream, its resources and every indirect object they reach are copied into the
//! target document under fresh object numbers. The form maps the page's crop box onto the unit
//! square, so callers place it exactly like a raster image.

use std::collections::BTreeMap;
use std::ops::Deref;

use hayro_syntax::Pdf;
use hayro_syntax::object::dict::keys::{
    COLORSPACE, EXT_G_STATE, FONT, GROUP, LENGTH, PATTERN, PROPERTIES, SHADING, XOBJECT,
};
use hayro_syntax::object::{Dict, MaybeRef, ObjRef, Object, ObjectIdentifier};
use hayro_syntax::page::Page;
use miniz_oxide::deflate::compress_to_vec_zlib;
use pdf_writer::{Chunk, Filter, Finish, Name, Null, Obj, Rect, Ref, Settings, Str};

const ZLIB_LEVEL: u8 = 6;

/// Hard ceiling on copied indirect objects per figure.
const MAX_IMPORTED_OBJECTS: usize = 65_536;

/// Hard ceiling on direct array/dictionary nesting.
const MAX_OBJECT_DEPTH: usize = 64;

/// Dictionary entries that point back into the source document's structure or metadata.
const SKIPPED_KEYS: [&[u8]; 10] = [
    b"AF",
    b"LastModified",
    b"Metadata",
    b"OC",
    b"OPI",
    b"PieceInfo",
    b"PtData",
    b"Ref",
    b"StructParent",
    b"StructParents",
];

/// Objects of an imported page, numbered locally from `1` (the form itself).
#[derive(Debug, Clone)]
pub(crate) struct ImportedForm {
    /// One chunk per indirect object; index `i` defines local object `i + 1`.
    objects: Vec<Chunk>,
}

impl ImportedForm {
    /// Number of indirect objects needed besides the form itself.
    pub(crate) fn dependency_count(&self) -> usize {
        self.objects.len().saturating_sub(1)
    }

    /// Yields every object renumbered so that the form is `form_ref` and its dependencies use
    /// `dependency_refs` in order.
    pub(crate) fn renumbered<'a>(
        &'a self,
        form_ref: Ref,
        dependency_refs: &'a [Ref],
    ) -> impl Iterator<Item = (Ref, Chunk)> + 'a {
        let map = move |local: Ref| match local.get() {
            1 => form_ref,
            id => usize::try_from(id - 2)
                .ok()
                .and_then(|index| dependency_refs.get(index))
                .copied()
                .unwrap_or(form_ref),
        };
        self.objects.iter().enumerate().map(move |(index, chunk)| {
            let target = index
                .checked_sub(1)
                .and_then(|dep| dependency_refs.get(dep))
                .copied()
                .unwrap_or(form_ref);
            (target, chunk.renumber(map))
        })
    }
}

/// Returns `true` if `bytes` is a PDF file rather than a bare content stream.
pub(crate) fn is_pdf_file(bytes: &[u8]) -> bool {
    bytes
        .get(..1024)
        .unwrap_or(bytes)
        .windows(5)
        .any(|window| window == b"%PDF-")
}

/// Imports page 1 of the PDF in `bytes`, or describes why it cannot be embedded.
pub(crate) fn import_first_page(bytes: &[u8]) -> Result<ImportedForm, String> {
    let pdf = Pdf::new(bytes.to_vec()).map_err(|err| format!("unreadable PDF figure: {err:?}"))?;
    let page = pdf
        .pages()
        .first()
        .ok_or_else(|| "PDF figure has no pages".to_owned())?;

    let mut importer = Importer {
        pdf: &pdf,
        local_ids: BTreeMap::new(),
        queue: Vec::new(),
        error: None,
    };
    let mut objects = vec![importer.write_form(page)?];
    while let Some(source) = importer.queue.get(objects.len() - 1).copied() {
        let id = local_ref(objects.len());
        objects.push(importer.write_object(source, id));
    }
    match importer.error {
        Some(error) => Err(error),
        None => Ok(ImportedForm { objects }),
    }
}

/// Local reference of the object at `index` (`0` is the form).
fn local_ref(index: usize) -> Ref {
    // `MAX_IMPORTED_OBJECTS` keeps this far below `i32::MAX`.
    Ref::new(i32::try_from(index).unwrap_or(i32::MAX - 1) + 1)
}

struct Importer<'a> {
    pdf: &'a Pdf,
    /// Local reference per source object; `None` marks a dangling source reference.
    local_ids: BTreeMap<(u32, i32), Option<Ref>>,
    /// Source objects in local numbering order, starting at local object `2`.
    queue: Vec<ObjRef>,
    error: Option<String>,
}

impl Importer<'_> {
    fn fail(&mut self, reason: &str) {
        self.error.get_or_insert_with(|| reason.to_owned());
    }

    fn write_form(&mut self, page: &Page<'_>) -> Result<Chunk, String> {
        let (width, height) = page.render_dimensions();
        if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
            return Err("PDF figure has an empty page box".to_owned());
        }
        let content = compress_to_vec_zlib(page.page_stream().unwrap_or(b""), ZLIB_LEVEL);
        let crop = page.intersected_crop_box();
        // Page space -> upright [0, width] x [0, height] -> unit square.
        let [a, b, c, d, e, f] = page.initial_transform(false).as_coeffs().map(|v| v as f32);

        let mut chunk = Chunk::with_settings(Settings { pretty: false });
        let mut form = chunk.form_xobject(local_ref(0), &content);
        form.filter(Filter::FlateDecode);
        form.bbox(Rect::new(
            crop.x0 as f32,
            crop.y0 as f32,
            crop.x1 as f32,
            crop.y1 as f32,
        ));
        form.matrix([
            a / width,
            b / height,
            c / width,
            d / height,
            e / width,
            f / height,
        ]);
        if let Some(group) = page.raw().get_raw::<Object<'_>>(GROUP) {
            self.write_value(&group, form.insert(Name(GROUP)), 0);
        }

        let source = page.resources();
        let mut resources = form.resources();
        for (key, dict) in [
            (EXT_G_STATE, &source.ext_g_states),
            (SHADING, &source.shadings),
            (PATTERN, &source.patterns),
            (XOBJECT, &source.x_objects),
            (COLORSPACE, &source.color_spaces),
            (FONT, &source.fonts),
            (PROPERTIES, &source.properties),
        ] {
            if !dict.is_empty() {
                let mut target = resources.insert(Name(key)).dict();
                self.write_entries(dict, &mut target, &[], 0);
            }
        }
        resources.finish();
        form.finish();
        Ok(chunk)
    }

    fn write_object(&mut self, source: ObjRef, id: Ref) -> Chunk {
        let mut chunk = Chunk::with_settings(Settings { pretty: false });
        match self.pdf.xref().get::<Object<'_>>(identifier(source)) {
            Some(Object::Stream(stream)) => {
                if stream.filters().contains(&hayro_syntax::Filter::Crypt) {
                    self.fail("encrypted streams in PDF figures are not supported");
                }
                let data = stream.raw_data();
                let mut target = chunk.stream(id, &data);
                self.write_entries(stream.dict(), &mut target, &[LENGTH], 0);
            }
            Some(object) => self.write_object_value(&object, chunk.indirect(id), 0),
            None => chunk.indirect(id).primitive(Null),
        }
        chunk
    }

    fn write_entries(
        &mut self,
        source: &Dict<'_>,
        target: &mut pdf_writer::Dict<'_>,
        skip: &[&[u8]],
        depth: usize,
    ) {
        for (name, value) in source.entries() {
            let key: &[u8] = name.deref();
            if !skip.contains(&key) && !SKIPPED_KEYS.contains(&key) {
                self.write_value(&value, target.insert(Name(key)), depth + 1);
            }
        }
    }

    fn write_value(&mut self, value: &MaybeRef<Object<'_>>, target: Obj<'_>, depth: usize) {
        match value {
            MaybeRef::Ref(source) => match self.map_ref(*source) {
                Some(local) => target.primitive(local),
                None => target.primitive(Null),
            },
            MaybeRef::NotRef(object) => self.write_object_value(object, target, depth),
        }
    }

    fn write_object_value(&mut self, object: &Object<'_>, target: Obj<'_>, depth: usize) {
        if depth > MAX_OBJECT_DEPTH {
            self.fail("PDF figure nests objects too deeply");
            target.primitive(Null);
            return;
        }
        match object {
            Object::Boolean(value) => target.primitive(*value),
            Object::Number(number) => {
                let value = number.as_f64();
                if value.fract() == 0.0 && value.abs() <= f64::from(i32::MAX) {
                    target.primitive(value as i32);
                } else {
                    target.primitive(value as f32);
                }
            }
            Object::String(string) => target.primitive(Str(string.as_ref())),
            Object::Name(name) => target.primitive(Name(name.deref())),
            Object::Dict(dict) => {
                self.write_entries(dict, &mut target.dict(), &[], depth);
            }
            Object::Array(array) => {
                let mut items = target.array();
                for item in array.raw_iter() {
                    self.write_value(&item, items.push(), depth + 1);
                }
            }
            // Streams are always indirect, so a direct one is malformed.
            Object::Null(_) | Object::Stream(_) => target.primitive(Null),
        }
    }

    /// Returns the local reference for `source`, queueing it for copying on first use.
    fn map_ref(&mut self, source: ObjRef) -> Option<Ref> {
        let key = (source.obj_number, source.gen_number);
        if let Some(known) = self.local_ids.get(&key) {
            return *known;
        }
        let exists = self
            .pdf
            .xref()
            .get::<Object<'_>>(identifier(source))
            .is_some();
        let local = if !exists {
            None
        } else if self.queue.len() >= MAX_IMPORTED_OBJECTS {
            self.fail("PDF figure has too many objects");
            None
        } else {
            self.queue.push(source);
            Some(local_ref(self.queue.len()))
        };
        self.local_ids.insert(key, local);
        local
    }
}

fn identifier(source: ObjRef) -> ObjectIdentifier {
    ObjectIdentifier::new(source.obj_number, source.gen_number)
}
