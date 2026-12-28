//! An action's field list describes the original form, even on the first page
//! of the primary document. An omitted or negative list must never expand to
//! fields from another input.
use super::*;
use crate::catalog::{CATALOG_WALK_DEPTH_LIMIT, CATALOG_WALK_NODE_LIMIT};
use crate::internal_destinations::RemappedOutlineTree;

struct Scope<'a> {
    source: &'a Document,
    input: usize,
    copies: &'a HashMap<(usize, ObjectId), ObjectId>,
    roots: &'a HashSet<ObjectId>,
    omitted: Option<&'a HashSet<ObjectId>>,
    annotations: HashSet<ObjectId>,
    renames: &'a HashMap<String, String>,
    // Limit the combined expansion of large or repeated select-all actions.
    remaining: usize,
    disabled: Vec<DisabledAction>,
}

impl Scope<'_> {
    /// Show/Hide takes a field name, an annotation reference or an array of both.
    /// A name must resolve in this input before a suffix can be applied.
    fn visibility(&mut self, target: &Document, action: &mut Dictionary) -> Option<()> {
        let original = action.get(b"T").ok()?;
        let mut map = |item: &Object| {
            if let Ok(id) = item.as_reference() {
                if self.annotations.contains(&id) {
                    return Some(Object::Reference(id));
                }
            }
            let name = lopdf::decode_text_string(deref_local(target, item)?).ok()?;
            let mut parent =
                action_dictionary(self.source, self.source.catalog().ok()?, b"AcroForm")?;
            for (depth, part) in name.split('.').enumerate() {
                if depth >= CATALOG_WALK_DEPTH_LIMIT || part.is_empty() {
                    return None;
                }
                let key = if depth == 0 {
                    b"Fields".as_slice()
                } else {
                    b"Kids"
                };
                let children = deref_local(self.source, parent.get(key).ok()?)?
                    .as_array()
                    .ok()?;
                self.remaining = self.remaining.checked_sub(children.len())?;
                let mut found = None;
                for child in children {
                    let id = child.as_reference().ok()?;
                    let field = self.source.get_dictionary(id).ok()?;
                    let Some(text) = field
                        .get(b"T")
                        .ok()
                        .and_then(|v| deref_local(self.source, v))
                    else {
                        continue;
                    };
                    if lopdf::decode_text_string(text).ok()? == part {
                        let copy = self.copies.get(&(self.input, id))?;
                        if (depth == 0 && !self.roots.contains(copy)) || found.is_some() {
                            return None;
                        }
                        found = Some(field);
                    }
                }
                parent = found?;
            }
            Some(lopdf::text_string(&calculation::renamed_field(
                &name,
                self.renames,
            )?))
        };
        let mapped = match deref_local(target, original)? {
            Object::Array(list) if !list.is_empty() => {
                Object::Array(list.iter().map(map).collect::<Option<_>>()?)
            }
            _ => map(original)?,
        };
        action.set("T", mapped);
        Some(())
    }

    /// Resolve names against the original hierarchy, and references against
    /// the already cloned action. Emit a positive list of terminal fields.
    fn select(&mut self, target: &Document, action: &mut Dictionary, submit: bool) -> Option<()> {
        let flags = match action.get(b"Flags") {
            Ok(value) => deref_local(target, value)?.as_i64().ok()?,
            Err(_) => 0,
        };
        // Reject whole PDFs, incremental saves, annotations, embedded forms
        // and unknown modes. Keep ordinary FDF, HTML and XFDF export options.
        if submit && flags & !(1 | 2 | 4 | 8 | 16 | 32 | 512 | 2048) != 0 {
            return None;
        }
        let exclude = flags & 1 != 0;
        let mut names = HashSet::new();
        let mut references = HashSet::new();
        if let Ok(list) = action.get(b"Fields") {
            let items = deref_local(target, list)?.as_array().ok()?;
            if items.is_empty() {
                return None;
            }
            for item in items {
                match deref_local(target, item)? {
                    text @ Object::String(..) => {
                        names.insert(lopdf::decode_text_string(text).ok()?);
                    }
                    Object::Dictionary(_) => {
                        references.insert(item.as_reference().ok()?);
                    }
                    _ => return None,
                }
            }
        }
        let all = !action.has(b"Fields");
        let form = action_dictionary(self.source, self.source.catalog().ok()?, b"AcroForm")?;
        let roots = deref_local(self.source, form.get(b"Fields").ok()?)?
            .as_array()
            .ok()?;
        self.remaining = self.remaining.checked_sub(roots.len())?;
        let mut pending = Vec::new();
        for root in roots.iter().rev() {
            pending.push((root, String::new(), false, false, 0));
        }
        let mut seen = HashSet::new();
        let mut seen_names = HashSet::new();
        let mut selected = Vec::new();
        while let Some((field, prefix, parent_selected, renamed, depth)) = pending.pop() {
            let id = field.as_reference().ok()?;
            if depth >= CATALOG_WALK_DEPTH_LIMIT || !seen.insert(id) {
                return None;
            }
            let copy = *self.copies.get(&(self.input, id))?;
            if depth == 0 && !self.roots.contains(&copy) {
                return None;
            }
            let field = self.source.get_dictionary(id).ok()?;
            let part =
                lopdf::decode_text_string(deref_local(self.source, field.get(b"T").ok()?)?).ok()?;
            let renamed = renamed || (depth == 0 && self.renames.get(&part) != Some(&part));
            let name = if depth == 0 {
                part
            } else {
                format!("{prefix}.{part}")
            };
            if !seen_names.insert(name.clone()) {
                return None;
            }
            // Consume both selectors if the form names a field both ways.
            let listed = names.remove(&name) | references.remove(&copy) | parent_selected;
            let mut terminal = true;
            let mut separate_widgets = false;
            if let Ok(kids) = field.get(b"Kids") {
                let kids = deref_local(self.source, kids)?.as_array().ok()?;
                self.remaining = self.remaining.checked_sub(kids.len())?;
                for kid in kids.iter().rev() {
                    let child = deref_local(self.source, kid)?.as_dict().ok()?;
                    // Separate widget annotations belong to the terminal field.
                    if !child.has(b"T")
                        && child.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Widget")
                    {
                        separate_widgets = true;
                        continue;
                    }
                    terminal = false;
                    pending.push((kid, name.clone(), listed, renamed, depth + 1));
                }
            }
            if terminal && (all || listed != exclude) {
                // Changing the submitted key would change the server's input.
                if submit && renamed {
                    return None;
                }
                // PDF.js expands a name to all the widgets of a shared field.
                // A reference to their parent alone resets none of them.
                selected.push(if separate_widgets && !submit {
                    lopdf::text_string(&calculation::renamed_field(&name, self.renames)?)
                } else {
                    Object::Reference(copy)
                });
            }
        }
        if !names.is_empty() || !references.is_empty() || selected.is_empty() {
            return None;
        }
        action.set("Fields", selected);
        if exclude {
            action.set("Flags", flags & !1);
        }
        Some(())
    }

    // Never turn an empty inclusion list into Reset All.
    fn subset_loss(
        target: &Document,
        action: &mut Dictionary,
        omitted: &HashSet<ObjectId>,
    ) -> Option<FormAction> {
        let subtype = action.get(b"S").ok()?;
        let kind = deref_local(target, subtype)?.as_name().ok()?;
        let (key, loss) = match kind {
            b"ResetForm" => (b"Fields".as_slice(), FormAction::Reset),
            b"SubmitForm" => (b"Fields".as_slice(), FormAction::Submit),
            b"Hide" => (b"T".as_slice(), FormAction::Visibility),
            _ => return None,
        };
        let value = action.get(key).ok()?;
        let removed = |v: &Object| v.as_reference().is_ok_and(|id| omitted.contains(&id));
        if removed(value) {
            return Some(loss);
        }
        let list = deref_local(target, value)?.as_array().ok()?;
        if list.iter().any(removed) {
            let kept: Vec<_> = list.iter().filter(|item| !removed(item)).cloned().collect();
            if kept.is_empty() {
                return Some(loss);
            }
            action.set(key, kept);
        }
        None
    }

    /// The shared destination walker has already bounded and expanded /Next.
    /// Dropping one action also drops its successors, never its siblings.
    fn keep(
        &mut self,
        target: &Document,
        node: &mut Object,
        script_kind: Option<FormAction>,
    ) -> bool {
        let Ok(action) = node.as_dict_mut() else {
            return true;
        };
        let disabled = match self.omitted {
            Some(ids) => Self::subset_loss(target, action, ids),
            None => match action
                .get(b"S")
                .ok()
                .and_then(|s| deref_local(target, s)?.as_name().ok())
            {
                Some(b"SubmitForm") => self
                    .select(target, action, true)
                    .is_none()
                    .then_some(FormAction::Submit),
                Some(b"ResetForm") => self
                    .select(target, action, false)
                    .is_none()
                    .then_some(FormAction::Reset),
                Some(b"Hide") => self
                    .visibility(target, action)
                    .is_none()
                    .then_some(FormAction::Visibility),
                Some(b"ImportData") => Some(FormAction::Import),
                Some(b"JavaScript") if script_kind.is_some() => {
                    let followed = action
                        .get(b"JS")
                        .ok()
                        .and_then(|js| lopdf::decode_text_string(deref_local(target, js)?).ok())
                        .and_then(|script| calculation::follow_renames(&script, self.renames));
                    if let Some(script) = followed {
                        action.set("JS", lopdf::text_string(&script));
                        None
                    } else {
                        script_kind
                    }
                }
                _ => None,
            },
        };
        if let Some(action) = disabled {
            self.disabled.push(DisabledAction {
                input: self.input,
                action,
            });
            return false;
        }
        let remove = match action.get_mut(b"Next") {
            Ok(Object::Array(items)) => {
                items.retain_mut(|item| self.keep(target, item, script_kind));
                items.is_empty()
            }
            Ok(one) => !self.keep(target, one, script_kind),
            Err(_) => false,
        };
        if remove {
            action.remove(b"Next");
        }
        true
    }

    fn owner(&mut self, target: &Document, dict: &mut Dictionary, button: bool) -> Result<()> {
        let script_kind = if button {
            FormAction::Button
        } else {
            FormAction::Script
        };
        for key in [b"A".as_slice(), b"OpenAction"] {
            if dict
                .get_mut(key)
                .is_ok_and(|action| !self.keep(target, action, Some(script_kind)))
            {
                dict.remove(key);
            }
        }
        if let Some(events) = action_dictionary(target, dict, b"AA") {
            let mut kept = Dictionary::new();
            for (event, root) in events.iter() {
                // Non-widget field parents and the catalog can still use
                // indirect actions. Reuse the same bounded chain resolution.
                let Some(mut action) =
                    remap_action_root(target, root, &mut |v| Ok(Some(v.clone())), &mut |v| {
                        Ok(v.clone())
                    })?
                else {
                    continue;
                };
                // Field triggers already followed their original names, including
                // triggers on a parent field with separate widget annotations.
                let checked = (button || dict.has(b"FT") || dict.has(b"T"))
                    && matches!(event.as_slice(), b"C" | b"F" | b"V" | b"K");
                if self.keep(target, &mut action, (!checked).then_some(script_kind)) {
                    kept.set(event.clone(), action);
                }
            }
            if kept.is_empty() {
                dict.remove(b"AA");
            } else {
                dict.set("AA", kept);
            }
        }
        Ok(())
    }
}

/// Work on each trigger's own copy so shared dictionaries and streams stay intact.
pub(super) fn scope_actions(
    context: &mut PageCloneContext,
    catalog: &mut Dictionary,
    outlines: &mut [(usize, RemappedOutlineTree)],
    names: &HashMap<usize, HashMap<String, String>>,
    mut disabled: Vec<DisabledAction>,
    omitted: Option<&HashSet<ObjectId>>,
) -> Result<Vec<DisabledAction>> {
    let target = &mut context.target;
    let roots = action_dictionary(target, catalog, b"AcroForm")
        .and_then(|form| {
            deref_local(target, form.get(b"Fields").ok()?)?
                .as_array()
                .ok()
        })
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_reference().ok())
        .collect();
    let empty = HashMap::new();
    let mut scopes: Vec<_> = (0..context.sources.len())
        .map(|input| Scope {
            source: context.sources[input],
            input,
            copies: &context.object_map,
            annotations: context.retained_pages[input]
                .values()
                .filter_map(|&page| target.get_dictionary(page).ok())
                .filter_map(|page| {
                    deref_local(target, page.get(b"Annots").ok()?)?
                        .as_array()
                        .ok()
                })
                .flatten()
                .filter_map(|item| item.as_reference().ok())
                .collect(),
            roots: &roots,
            omitted,
            renames: names.get(&input).unwrap_or(&empty),
            remaining: CATALOG_WALK_NODE_LIMIT,
            disabled: Vec::new(),
        })
        .collect();
    scopes[0].owner(target, catalog, false)?;
    for (input, tree) in outlines {
        let source = &mut scopes[*input];
        for node in &mut tree.nodes {
            source.owner(target, &mut node.dict, false)?;
        }
    }
    // A source's expansion budget must not depend on hash iteration order.
    let mut triggers = Vec::new();
    for (&(input, _), &copy) in &context.object_map {
        if let Some(Object::Dictionary(dict)) = target.objects.get(&copy) {
            if dict.has(b"A") || dict.has(b"AA") || dict.has(b"Annots") {
                triggers.push((input, copy));
            }
        }
    }
    triggers.sort_unstable();
    for (input, copy) in triggers {
        let dict = target.get_dictionary(copy)?;
        let subtype = dict
            .get(b"Subtype")
            .ok()
            .and_then(|s| deref_local(target, s)?.as_name().ok());
        let widget = subtype == Some(b"Widget");
        let inline = dict
            .get(b"Annots")
            .ok()
            .and_then(|v| deref_local(target, v)?.as_array().ok())
            .filter(|items| {
                items
                    .iter()
                    .any(|item| matches!(item, Object::Dictionary(_)))
            });
        let triggered = matches!(subtype, Some(b"Widget" | b"Link")) && dict.has(b"A");
        if !dict.has(b"AA") && !triggered && inline.is_none() {
            continue;
        }
        let mut owner = dict.clone();
        let source = &mut scopes[input];
        source.owner(target, &mut owner, widget)?;
        if let Some(items) = inline {
            let mut items = items.clone();
            for item in &mut items {
                if let Object::Dictionary(annotation) = item {
                    let widget = annotation.get(b"Subtype").and_then(Object::as_name).ok()
                        == Some(b"Widget");
                    source.owner(target, annotation, widget)?;
                }
            }
            owner.set("Annots", items);
        }
        *target.get_dictionary_mut(copy)? = owner;
    }
    disabled.extend(scopes.into_iter().flat_map(|s| s.disabled));
    Ok(disabled)
}
