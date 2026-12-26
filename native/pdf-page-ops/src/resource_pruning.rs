//! Leaves the pictures, fonts and other named resources of removed pages out
//! of a page edit's output.
//!
//! Pages often share one resource dictionary, so copying a kept page's
//! dictionary brings everything the removed pages drew. The names that kept
//! content holds decide what stays. Names are searched without parsing the
//! content, so a reader that takes odd content another way still finds what it
//! names. A stream that does not decode keeps every name it could look up.
use super::*;
use std::rc::Rc;

/// The resource categories whose names are followed and pruned. Color spaces
/// stay: images, shadings and groups may name them outside a content stream.
const CATEGORIES: [&[u8]; 6] = [
    b"XObject",
    b"Font",
    b"Pattern",
    b"Shading",
    b"ExtGState",
    b"Properties",
];
const XOBJECT: usize = 0;
const FONT: usize = 1;
const PATTERN: usize = 2;
const SHADING: usize = 3;
const EXT_G_STATE: usize = 4;
const PROPERTIES: usize = 5;

/// Resources looked up in all; past it nothing is pruned.
const MAX_STEPS: usize = 4_000_000;

/// Fields above an annotation; past it its `/DA` counts as unreadable.
const MAX_FIELD_DEPTH: usize = 64;

/// Names with the category their operator looks them up in, if it is clear.
type Names = HashSet<(Option<usize>, Vec<u8>)>;
/// Resource dictionaries a name is looked up in, innermost first.
type Scope = Rc<Vec<Place>>;

/// A dictionary by the object that holds it and the keys that lead to it.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Place {
    object: ObjectId,
    path: Vec<Vec<u8>>,
}

impl Place {
    fn object(object: ObjectId) -> Self {
        Self {
            object,
            path: Vec::new(),
        }
    }

    fn dictionary<'a>(&self, document: &'a Document) -> Option<&'a Dictionary> {
        let mut dictionary = object_dictionary(document.objects.get(&self.object)?)?;
        for key in &self.path {
            dictionary = dictionary.get(key).ok()?.as_dict().ok()?;
        }
        Some(dictionary)
    }

    fn dictionary_mut<'a>(&self, document: &'a mut Document) -> Option<&'a mut Dictionary> {
        let mut dictionary = match document.objects.get_mut(&self.object)? {
            Object::Dictionary(dictionary) => dictionary,
            Object::Stream(stream) => &mut stream.dict,
            _ => return None,
        };
        for key in &self.path {
            dictionary = dictionary.get_mut(key).ok()?.as_dict_mut().ok()?;
        }
        Some(dictionary)
    }

    /// The dictionary or stream under `key`, wherever it is stored.
    fn child(&self, document: &Document, key: &[u8]) -> Option<Self> {
        let value = self.dictionary(document)?.get(key).ok()?;
        match document.dereference(value).ok()? {
            (Some(id), object) => object_dictionary(object).map(|_| Self::object(id)),
            (None, Object::Dictionary(_)) => {
                let mut path = self.path.clone();
                path.push(key.to_vec());
                Some(Self {
                    object: self.object,
                    path,
                })
            }
            _ => None,
        }
    }

    fn stream<'a>(&self, document: &'a Document) -> Option<&'a Stream> {
        if !self.path.is_empty() {
            return None;
        }
        document.objects.get(&self.object)?.as_stream().ok()
    }
}

fn object_dictionary(object: &Object) -> Option<&Dictionary> {
    match object {
        Object::Dictionary(dictionary) => Some(dictionary),
        Object::Stream(stream) => Some(&stream.dict),
        _ => None,
    }
}

fn name_of<'a>(document: &'a Document, dictionary: &'a Dictionary, key: &[u8]) -> Option<&'a [u8]> {
    document
        .dereference(dictionary.get(key).ok()?)
        .ok()?
        .1
        .as_name()
        .ok()
}

/// Every object `pages` of `document` reach, except other pages.
pub(crate) fn objects_reached_by_pages(
    document: &Document,
    pages: impl IntoIterator<Item = ObjectId>,
) -> HashSet<ObjectId> {
    let mut reached = HashSet::new();
    let mut pending = Vec::new();
    for page in pages {
        if let Ok(Some(resources)) = resolve_inherited_object(document, page, b"Resources") {
            pending.push(resources);
        }
        if let Ok(page) = document.get_dictionary(page) {
            pending.extend(outgoing(page));
        }
        while let Some(object) = pending.pop() {
            match object {
                Object::Reference(id) => {
                    let Some(object) = document.objects.get(id) else {
                        continue;
                    };
                    let is_page = object_dictionary(object)
                        .and_then(|dictionary| name_of(document, dictionary, b"Type"))
                        .is_some_and(|kind| matches!(kind, b"Page" | b"Pages"));
                    if !is_page && reached.insert(*id) {
                        pending.push(object);
                    }
                }
                Object::Array(items) => pending.extend(items),
                other => pending.extend(object_dictionary(other).into_iter().flat_map(outgoing)),
            }
        }
    }
    reached
}

/// Resource names can be anything, including /P and /Parent. The walk stops
/// at page objects themselves and visits each indirect object only once.
fn outgoing(dictionary: &Dictionary) -> impl Iterator<Item = &Object> {
    dictionary.iter().map(|(_, value)| value)
}

/// Drops from the resource dictionaries of `pages` the names no kept content
/// uses, when their object is one of `removed`, the objects removed pages
/// reach. An entry stored in place has no object of its own and goes when
/// unused. `read` gives a stream with its encoded bytes.
pub(crate) fn prune_removed_page_resources(
    document: &mut Document,
    pages: &[ObjectId],
    removed: &HashSet<ObjectId>,
    read: impl Fn(ObjectId, &Stream) -> Option<Stream>,
) {
    if removed.is_empty() {
        return;
    }
    let mut walk = Walk {
        document: &*document,
        read,
        used: HashMap::new(),
        content: HashMap::new(),
        kept_scopes: HashSet::new(),
        seen: HashSet::new(),
        pending: Vec::new(),
        steps: 0,
    };
    for page in pages {
        walk.page(*page);
        walk.finish();
    }
    walk.catalog();
    walk.finish();
    if walk.steps >= MAX_STEPS {
        return;
    }
    let used = walk.used;
    for (place, names) in used {
        let Some(names) = names else { continue };
        let shared = removed.contains(&place.object);
        let Some(dictionary) = place.dictionary_mut(document) else {
            continue;
        };
        let stays = |name: &Vec<u8>, value: &Object| {
            names.contains(name)
                || match value {
                    Object::Reference(id) => !shared && !removed.contains(id),
                    _ => false,
                }
        };
        if dictionary.iter().all(|(name, value)| stays(name, value)) {
            continue;
        }
        *dictionary = std::mem::take(dictionary)
            .into_iter()
            .filter(|(name, value)| stays(name, value))
            .collect();
    }
}

struct Walk<'a, R> {
    document: &'a Document,
    read: R,
    /// The names in use of each category dictionary; `None` keeps them all.
    used: HashMap<Place, Option<HashSet<Vec<u8>>>>,
    /// The names of each form, pattern and glyph; `None` could not be read.
    content: HashMap<ObjectId, Option<Rc<Names>>>,
    kept_scopes: HashSet<Scope>,
    seen: HashSet<(usize, Place, Scope)>,
    pending: Vec<(usize, Place, Scope)>,
    steps: usize,
}

impl<R: Fn(ObjectId, &Stream) -> Option<Stream>> Walk<'_, R> {
    fn finish(&mut self) {
        while let Some((category, place, scope)) = self.pending.pop() {
            self.resource(category, &place, &scope);
        }
    }

    fn draw(&mut self, category: usize, place: Place, scope: &Scope) {
        self.steps += 1;
        if self.steps >= MAX_STEPS {
            self.pending.clear();
            return;
        }
        let item = (category, place, scope.clone());
        if !self.seen.contains(&item) {
            self.seen.insert(item.clone());
            self.pending.push(item);
        }
    }

    /// `scope` inside a page, form, pattern or Type 3 font: its own resources
    /// come first, and what they lack is looked up further out, as readers do.
    fn enter(&mut self, holder: &Place, scope: &Scope) -> Scope {
        let Some(resources) = holder.child(self.document, b"Resources") else {
            return scope.clone();
        };
        if scope.first() == Some(&resources) {
            return scope.clone();
        }
        for category in CATEGORIES {
            if let Some(place) = resources.child(self.document, category) {
                self.used
                    .entry(place)
                    .or_insert_with(|| Some(HashSet::new()));
            }
        }
        let outer = scope.iter().filter(|place| **place != resources).cloned();
        Rc::new(std::iter::once(resources.clone()).chain(outer).collect())
    }

    fn resolve(&mut self, category: usize, name: &[u8], scope: &Scope) {
        for resources in scope.iter() {
            let Some(place) = resources.child(self.document, CATEGORIES[category]) else {
                continue;
            };
            let defined = place
                .dictionary(self.document)
                .and_then(|dictionary| dictionary.get(name).ok())
                .and_then(|value| self.document.dereference(value).ok())
                .is_some_and(|(_, value)| !matches!(value, Object::Null));
            if !defined {
                continue;
            }
            if let Some(Some(names)) = self.used.get_mut(&place) {
                if !names.contains(name) {
                    names.insert(name.to_vec());
                }
            }
            if let Some(entry) = place.child(self.document, name) {
                self.draw(category, entry, scope);
            }
            return;
        }
    }

    fn keep_category(&mut self, resources: &Place, category: usize, scope: &Scope) {
        let Some(place) = resources.child(self.document, CATEGORIES[category]) else {
            return;
        };
        let names = place
            .dictionary(self.document)
            .into_iter()
            .flat_map(Dictionary::iter)
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        for name in names {
            if let Some(entry) = place.child(self.document, &name) {
                self.draw(category, entry, scope);
            }
        }
        self.used.insert(place, None);
    }

    fn use_names(&mut self, names: Option<&Names>, scope: &Scope) {
        match names {
            Some(names) => {
                for (category, name) in names {
                    match category {
                        Some(category) => self.resolve(*category, name, scope),
                        None => {
                            for category in 0..CATEGORIES.len() {
                                self.resolve(category, name, scope);
                            }
                        }
                    }
                }
            }
            None if self.kept_scopes.insert(scope.clone()) => {
                for resources in scope.iter() {
                    for category in 0..CATEGORIES.len() {
                        self.keep_category(resources, category, scope);
                    }
                }
            }
            None => {}
        }
    }

    /// A form, tiling pattern or glyph.
    fn stream(&mut self, place: &Place, scope: &Scope) {
        let Some(stream) = place.stream(self.document) else {
            return;
        };
        let scope = self.enter(place, scope);
        let names = match self.content.get(&place.object) {
            Some(names) => names.clone(),
            None => {
                let names = self.decoded(place.object, stream).map(|bytes| {
                    let mut names = Names::new();
                    collect_names(&bytes, &mut names);
                    Rc::new(names)
                });
                self.content.insert(place.object, names.clone());
                names
            }
        };
        self.use_names(names.as_deref(), &scope);
    }

    fn decoded(&self, id: ObjectId, stream: &Stream) -> Option<Vec<u8>> {
        // The data of a stream with `/F` is in another file.
        if stream.dict.has(b"F") {
            return None;
        }
        let stream = (self.read)(id, stream)?;
        let limit = MAX_DECOMPRESSED_PDF_STREAM_BYTES;
        let filters = self.filters(&stream.dict)?;
        // lopdf returns what a damaged stream gave up to the damage. Only
        // Flate tells it from a whole one, by its checksum.
        let packed = match filters.split_last() {
            None => return (stream.content.len() <= limit).then_some(stream.content),
            Some((&b"FlateDecode", [])) => stream.content.clone(),
            Some((&b"FlateDecode", armor))
                if armor
                    .iter()
                    .all(|name| matches!(*name, b"ASCII85Decode" | b"ASCIIHexDecode")) =>
            {
                let armor = armor.iter().map(|name| Object::Name(name.to_vec()));
                let armored = Stream::new(
                    dictionary! { "Filter" => armor.collect::<Vec<_>>() },
                    stream.content.clone(),
                );
                armored.decompressed_content_with_limit(limit).ok()?
            }
            Some(_) => return None,
        };
        let mut content = Vec::new();
        flate2::read::ZlibDecoder::new(packed.as_slice())
            .take(limit as u64 + 1)
            .read_to_end(&mut content)
            .ok()?;
        if stream.dict.has(b"DecodeParms") {
            return decompressed_stream_with_limit_in_document(self.document, &stream, limit).ok();
        }
        (content.len() <= limit).then_some(content)
    }

    fn filters<'d>(&'d self, dictionary: &'d Dictionary) -> Option<Vec<&'d [u8]>> {
        let Ok(filter) = dictionary.get(b"Filter") else {
            return Some(Vec::new());
        };
        match self.document.dereference(filter).ok()?.1 {
            Object::Null => Some(Vec::new()),
            Object::Name(name) => Some(vec![name.as_slice()]),
            Object::Array(names) => names
                .iter()
                .map(|name| self.document.dereference(name).ok()?.1.as_name().ok())
                .collect(),
            _ => None,
        }
    }

    fn page(&mut self, page: ObjectId) {
        let place = Place::object(page);
        let Some(dictionary) = place.dictionary(self.document) else {
            return;
        };
        let scope = self.enter(&place, &Scope::default());
        let names = self.page_names(dictionary);
        self.use_names(names.as_ref(), &scope);

        let document = self.document;
        let annotations = match dictionary.get(b"Annots").map(|a| document.dereference(a)) {
            Err(_) | Ok(Ok((_, Object::Null))) => return,
            Ok(Ok((_, Object::Array(annotations)))) => annotations,
            Ok(_) => return self.use_names(None, &scope),
        };
        for annotation in annotations {
            let annotation = match document.dereference(annotation) {
                Ok((_, Object::Dictionary(annotation))) => annotation,
                Ok((_, Object::Null)) => continue,
                _ => {
                    self.use_names(None, &scope);
                    continue;
                }
            };
            // Appearances in every state, and the icons of a button.
            let mut appearances = Vec::new();
            for key in [b"AP".as_slice(), b"MK"] {
                if let Ok(value) = annotation.get(key) {
                    appearances.extend(self.drawn_below(value, Some(&scope)));
                }
            }
            // A reader that draws the text anew takes the font from the
            // appearance it replaces or from the page.
            let names = self.default_appearance(annotation);
            if names.as_ref().is_some_and(HashSet::is_empty) {
                continue;
            }
            self.use_names(names.as_ref(), &scope);
            for appearance in appearances {
                let scope = self.enter(&Place::object(appearance), &scope);
                self.use_names(names.as_ref(), &scope);
            }
        }
    }

    /// The names in the `/DA` of an annotation or the fields above it. `None`
    /// when it cannot be read.
    fn default_appearance(&self, annotation: &Dictionary) -> Option<Names> {
        let mut names = Names::new();
        let mut field = annotation;
        for _ in 0..MAX_FIELD_DEPTH {
            if let Ok(appearance) = field.get(b"DA") {
                match self.document.dereference(appearance).ok()?.1 {
                    Object::String(appearance, _) => {
                        collect_names(appearance, &mut names);
                        return Some(names);
                    }
                    Object::Null => {}
                    _ => return None,
                }
            }
            let Ok(parent) = field.get(b"Parent") else {
                return Some(names);
            };
            match self.document.dereference(parent) {
                Ok((_, Object::Dictionary(parent))) => field = parent,
                _ => return Some(names),
            }
        }
        None
    }

    fn page_names(&self, page: &Dictionary) -> Option<Names> {
        let mut names = Names::new();
        let Ok(contents) = page.get(b"Contents") else {
            return Some(names);
        };
        let mut joined = Vec::new();
        let parts = match self.document.dereference(contents).ok()?.1 {
            Object::Array(parts) => parts.as_slice(),
            _ => std::slice::from_ref(contents),
        };
        for part in parts {
            match self.document.dereference(part).ok()? {
                (Some(id), Object::Stream(stream)) => {
                    let content = self.decoded(id, stream)?;
                    if joined.len() + content.len() > MAX_DECOMPRESSED_PDF_STREAM_BYTES {
                        return None;
                    }
                    // Readers disagree whether a token may cross two streams.
                    if parts.len() > 1 {
                        collect_names(&content, &mut names);
                    }
                    joined.extend(content);
                }
                (_, Object::Null) => {}
                _ => return None,
            }
        }
        collect_names(&joined, &mut names);
        Some(names)
    }

    /// Forms outside the pages: field appearances, named appearances and page
    /// templates. The form's `/DR` fonts serve every `/DA`, now and later.
    fn catalog(&mut self) {
        let Ok(catalog) = self.document.catalog() else {
            return;
        };
        if let Ok(names) = catalog.get(b"Names") {
            self.drawn_below(names, None);
        }
        let Ok(form) = catalog.get(b"AcroForm") else {
            return;
        };
        self.drawn_below(form, None);
        let resources = match self.document.dereference(form) {
            Ok((Some(id), _)) => Place::object(id).child(self.document, b"DR"),
            Ok((None, Object::Dictionary(_))) => self
                .document
                .trailer
                .get(b"Root")
                .and_then(Object::as_reference)
                .ok()
                .and_then(|root| Place::object(root).child(self.document, b"AcroForm"))
                .and_then(|form| form.child(self.document, b"DR")),
            _ => None,
        };
        if let Some(resources) = resources {
            let scope = Rc::new(vec![resources.clone()]);
            self.keep_category(&resources, FONT, &scope);
        }
    }

    /// Draws each form `object` leads to without passing a page or a form, and
    /// gives them.
    fn drawn_below(&mut self, object: &Object, page_scope: Option<&Scope>) -> Vec<ObjectId> {
        let document = self.document;
        let scope = page_scope.cloned().unwrap_or_default();
        let mut drawn = Vec::new();
        let mut seen = HashSet::new();
        let mut pending = vec![object];
        while let Some(object) = pending.pop() {
            let Ok((id, object)) = document.dereference(object) else {
                continue;
            };
            if id.is_some_and(|id| !seen.insert(id)) {
                continue;
            }
            match (id, object) {
                (Some(id), Object::Stream(_)) => {
                    self.draw(XOBJECT, Place::object(id), &scope);
                    drawn.push(id);
                }
                (_, Object::Array(items)) => pending.extend(items),
                (id, Object::Dictionary(dictionary)) => {
                    match (id, name_of(document, dictionary, b"Type")) {
                        (Some(id), Some(b"Template")) => self.page(id),
                        (_, Some(b"Page" | b"Pages" | b"Template")) => {}
                        // An appearance state named /P, /DR, etc. is a drawing,
                        // not a link back to a page or a catalog entry.
                        _ if page_scope.is_some() => pending.extend(outgoing(dictionary)),
                        _ => pending.extend(
                            dictionary
                                .iter()
                                .filter(|(key, _)| {
                                    !matches!(
                                        key.as_slice(),
                                        b"Parent" | b"P" | b"DR" | b"EmbeddedFiles" | b"XFA"
                                    )
                                })
                                .map(|(_, value)| value),
                        ),
                    }
                }
                _ => {}
            }
        }
        drawn
    }

    fn resource(&mut self, category: usize, place: &Place, scope: &Scope) {
        let document = self.document;
        let Some(dictionary) = place.dictionary(document) else {
            return;
        };
        match category {
            XOBJECT => {
                let subtype = name_of(document, dictionary, b"Subtype");
                if !matches!(subtype, Some(b"Image" | b"PS")) {
                    self.stream(place, scope);
                }
            }
            PATTERN if place.stream(document).is_some() => self.stream(place, scope),
            PATTERN => {
                if let Some(state) = place.child(document, b"ExtGState") {
                    self.draw(EXT_G_STATE, state, scope);
                }
            }
            FONT if dictionary.has(b"CharProcs") => {
                let scope = self.enter(place, scope);
                let Some(glyphs) = place.child(document, b"CharProcs") else {
                    return;
                };
                for (name, _) in glyphs
                    .dictionary(document)
                    .into_iter()
                    .flat_map(Dictionary::iter)
                {
                    if let Some(glyph) = glyphs.child(document, name) {
                        self.stream(&glyph, &scope);
                    }
                }
            }
            EXT_G_STATE => {
                if let Some(group) = place
                    .child(document, b"SMask")
                    .and_then(|mask| mask.child(document, b"G"))
                {
                    self.draw(XOBJECT, group, scope);
                }
                let Ok(font) = dictionary.get(b"Font") else {
                    return;
                };
                let font = document
                    .dereference(font)
                    .and_then(|(_, font)| font.as_array())
                    .ok()
                    .and_then(|font| document.dereference(font.first()?).ok());
                match font {
                    Some((Some(font), _)) => self.draw(FONT, Place::object(font), scope),
                    // No place names a font that the state holds itself.
                    _ => self.use_names(None, scope),
                }
            }
            _ => {}
        }
    }
}

/// Every name in `bytes`, wherever it stands.
fn collect_names(bytes: &[u8], names: &mut Names) {
    let mut rest = bytes;
    while let Some(slash) = rest.iter().position(|byte| *byte == b'/') {
        rest = &rest[slash + 1..];
        let (raw, after) = regular_run(rest);
        rest = after;
        let category = category_of_use(after);
        let mut add = |name: Vec<u8>| {
            let entry = (category, name);
            if !names.contains(&entry) {
                names.insert(entry);
            }
        };
        if raw.contains(&b'#') {
            add(unescaped_name(raw));
        }
        add(raw.to_vec());
    }
}

fn regular_run(bytes: &[u8]) -> (&[u8], &[u8]) {
    let end = bytes
        .iter()
        .position(|byte| b"\0\t\n\x0c\r ()<>[]{}/%".contains(byte))
        .unwrap_or(bytes.len());
    bytes.split_at(end)
}

/// The category the operator right after a name looks it up in. `None` when
/// something else follows.
fn category_of_use(after: &[u8]) -> Option<usize> {
    let start = after
        .iter()
        .position(|byte| !b"\0\t\n\x0c\r ".contains(byte))?;
    match regular_run(&after[start..]).0 {
        b"Do" => Some(XOBJECT),
        b"gs" => Some(EXT_G_STATE),
        b"sh" => Some(SHADING),
        b"scn" | b"SCN" => Some(PATTERN),
        b"BDC" | b"DP" => Some(PROPERTIES),
        size if !size.is_empty() && size.iter().all(|byte| b"+-.0123456789".contains(byte)) => {
            let after = &after[start + size.len()..];
            let start = after
                .iter()
                .position(|byte| !b"\0\t\n\x0c\r ".contains(byte))?;
            (regular_run(&after[start..]).0 == b"Tf").then_some(FONT)
        }
        _ => None,
    }
}

fn unescaped_name(raw: &[u8]) -> Vec<u8> {
    let digit = |byte: Option<&u8>| char::from(*byte?).to_digit(16);
    let mut name = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        match (
            raw[index],
            digit(raw.get(index + 1)),
            digit(raw.get(index + 2)),
        ) {
            (b'#', Some(high), Some(low)) => {
                name.push((high * 16 + low) as u8);
                index += 3;
            }
            (byte, ..) => {
                name.push(byte);
                index += 1;
            }
        }
    }
    name
}
