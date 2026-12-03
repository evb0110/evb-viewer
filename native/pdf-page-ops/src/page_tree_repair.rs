use super::*;
use evb_native_support::output::AtomicOutput;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PageTreeWalkMode {
    Strict,
    Enumerate,
}

/// Single bounded page-tree walk shared by `PageTreeResolver::validated`
/// (`Strict`) and `PageTreeResolver::for_each_page_id_with_count` (`Enumerate`).
pub(crate) fn walk_page_tree<F>(
    document: &impl PdfObjectSource,
    root_pages_id: ObjectId,
    mode: PageTreeWalkMode,
    mut visit: F,
) -> Result<u64>
where
    F: FnMut(ObjectId) -> Result<()>,
{
    walk_page_tree_with_ancestors(document, root_pages_id, mode, |page_id, _| visit(page_id))
}

/// Same bounded page-tree walk as `walk_page_tree`, passing each leaf page its
/// root-to-parent `/Kids` ancestor chain so inheritable attributes resolve in
/// one pass without consulting `/Parent`.
pub(crate) fn walk_page_tree_with_ancestors<F>(
    document: &impl PdfObjectSource,
    root_pages_id: ObjectId,
    mode: PageTreeWalkMode,
    mut visit: F,
) -> Result<u64>
where
    F: FnMut(ObjectId, &[ObjectId]) -> Result<()>,
{
    let mut in_path = HashSet::new();
    let mut visited = HashSet::new();
    let mut ancestors = Vec::new();
    walk_page_tree_node(
        document,
        root_pages_id,
        mode,
        &mut in_path,
        &mut visited,
        &mut ancestors,
        0,
        &mut visit,
    )
}

#[allow(clippy::too_many_arguments)]
fn walk_page_tree_node<F>(
    document: &impl PdfObjectSource,
    node_id: ObjectId,
    mode: PageTreeWalkMode,
    in_path: &mut HashSet<ObjectId>,
    visited: &mut HashSet<ObjectId>,
    ancestors: &mut Vec<ObjectId>,
    depth: usize,
    visit: &mut F,
) -> Result<u64>
where
    F: FnMut(ObjectId, &[ObjectId]) -> Result<()>,
{
    if depth >= PAGE_TREE_DEPTH_LIMIT {
        return Err("PDF page tree exceeded the structural depth limit".into());
    }
    if !in_path.insert(node_id) {
        return Err("PDF page tree contains a reference cycle".into());
    }
    if !visited.insert(node_id) {
        in_path.remove(&node_id);
        return Err("PDF page tree shares a node across multiple branches".into());
    }

    let dictionary = page_tree_dictionary(document, node_id)?;
    let result = match page_tree_node_kind(dictionary)? {
        PageTreeNodeKind::Page => {
            visit(node_id, ancestors)?;
            Ok(1)
        }
        PageTreeNodeKind::Pages => {
            let kids = page_tree_kids(document, dictionary)?;
            let strict_declared = match mode {
                PageTreeWalkMode::Strict => Some(page_tree_count(document, dictionary)?),
                PageTreeWalkMode::Enumerate => None,
            };
            let flat_candidate = strict_declared
                .is_some_and(|declared| declared == u64::try_from(kids.len()).unwrap_or(u64::MAX));
            ancestors.push(node_id);
            let mut actual_count = 0_u64;
            let mut kids_result = Ok(());
            for (kid_index, kid) in kids.iter().enumerate() {
                let kid_id = match page_tree_child_id(kid) {
                    Ok(kid_id) => kid_id,
                    Err(error) => {
                        kids_result = Err(error);
                        break;
                    }
                };
                let running_before = actual_count;
                let kid_count = match walk_page_tree_node(
                    document,
                    kid_id,
                    mode,
                    in_path,
                    visited,
                    ancestors,
                    depth + 1,
                    visit,
                ) {
                    Ok(kid_count) => kid_count,
                    Err(error) => {
                        kids_result = Err(error);
                        break;
                    }
                };
                if flat_candidate && kid_count == 1 && running_before != kid_index as u64 {
                    kids_result = Err(format!(
                        "its counts place another page at {}",
                        running_before + 1
                    )
                    .into());
                    break;
                }
                match actual_count.checked_add(kid_count) {
                    Some(next) => actual_count = next,
                    None => {
                        kids_result = Err("PDF page tree page count overflow".into());
                        break;
                    }
                }
            }
            ancestors.pop();
            kids_result.and_then(|()| {
                if let Some(declared_count) = strict_declared {
                    if actual_count != declared_count {
                        return Err(format!(
                            "PDF page tree node {} {} R declared {declared_count} pages but contains {actual_count}",
                            node_id.0, node_id.1
                        )
                        .into());
                    }
                }
                Ok(actual_count)
            })
        }
    };
    in_path.remove(&node_id);
    result
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum PageTreeDamageClass {
    CountSubtree,
    DirectPage,
    MissingType,
    CountOver,
    InvalidKid,
}

impl PageTreeDamageClass {
    fn label(self) -> &'static str {
        match self {
            Self::CountSubtree => "stale subtree /Count",
            Self::DirectPage => "inline page dictionary in /Kids",
            Self::MissingType => "missing /Type on page-tree node",
            Self::CountOver => "root /Count larger than leaf count",
            Self::InvalidKid => "invalid or null entry in /Kids",
        }
    }
}

#[derive(Clone, Debug)]
struct PromotedInlinePage {
    new_id: ObjectId,
    dictionary: Dictionary,
    spelling_source_id: ObjectId,
    spelling_prefix: Vec<u8>,
}

#[derive(Clone, Debug)]
struct NodeRepairUpdate {
    node_id: ObjectId,
    set_type: Option<&'static [u8]>,
    set_count: Option<i64>,
    set_kids: Option<Vec<Object>>,
}

#[derive(Clone, Debug)]
pub(crate) struct PageTreeRepairActions {
    pub(crate) classes: Vec<PageTreeDamageClass>,
    pub(crate) expected_leaves: Vec<ObjectId>,
    updates: Vec<NodeRepairUpdate>,
    promoted_pages: Vec<PromotedInlinePage>,
}

impl PageTreeRepairActions {
    pub(crate) fn summary_reason(&self) -> String {
        let mut labels = Vec::new();
        for class in &self.classes {
            let label = class.label();
            if !labels.contains(&label) {
                labels.push(label);
            }
        }
        format!("PDF page tree has repairable damage: {}", labels.join(", "))
    }
}

#[derive(Debug)]
pub(crate) enum PageTreeRepairPlan {
    Clean { page_count: u32 },
    Repairable(Box<PageTreeRepairActions>),
    Unsupported(String),
    TooLarge(String),
}

enum PlannerOutcome {
    Ok(u64),
    Unsupported(String),
    TooLarge(String),
}

/// Keys that belong exclusively to a `/Page` leaf (never valid on a `/Pages`
/// intermediate or root node per ISO 32000-1 Tables 29-30).
const PAGE_ONLY_KEYS: &[&[u8]] = &[
    b"Contents",
    b"Annots",
    b"Thumb",
    b"B",
    b"Dur",
    b"Trans",
    b"StructParents",
    b"ArtBox",
    b"BleedBox",
    b"TrimBox",
    b"UserUnit",
    b"Tabs",
    b"Group",
];

/// Keys that identify a dictionary in a kid slot as a recognizable untyped page
/// leaf (when `/Type`, `/Kids`, and `/Count` are absent).
const RECOGNIZABLE_PAGE_KEYS: &[&[u8]] = &[
    b"Parent",
    b"MediaBox",
    b"CropBox",
    b"Resources",
    b"Contents",
    b"Annots",
    b"Rotate",
    b"StructParents",
    b"UserUnit",
];

/// Keys belonging to non-page structural objects (Catalog, Font, Stream,
/// Outline, Annotation) that disqualify an untyped dictionary from being a page.
const NON_PAGE_STRUCTURAL_KEYS: &[&[u8]] = &[
    b"Pages",
    b"Subtype",
    b"Filter",
    b"Length",
    b"FontDescriptor",
    b"BaseFont",
    b"Root",
    b"First",
    b"Last",
    b"Next",
    b"Prev",
];

fn has_any_key(dict: &Dictionary, keys: &[&[u8]]) -> bool {
    keys.iter().any(|key| dict.has(key))
}

fn is_recognizable_untyped_leaf(dict: &Dictionary) -> bool {
    !dict.has(b"Kids")
        && !dict.has(b"Count")
        && !dict.has(b"Type")
        && has_any_key(dict, RECOGNIZABLE_PAGE_KEYS)
        && !has_any_key(dict, NON_PAGE_STRUCTURAL_KEYS)
}

enum ResolvedKid<'a> {
    InvalidNonDict,
    Dictionary { id: ObjectId, dict: &'a Dictionary },
    Unsupported(String),
}

/// Resolves an indirect reference inside `/Kids` within `PDF_REFERENCE_LIMIT`,
/// distinguishing null/free/non-dictionary objects (L-26) from reference cycles
/// or indirect-to-indirect chains.
fn resolve_kid_reference<'a>(document: &'a Document, kid_id: ObjectId) -> ResolvedKid<'a> {
    let mut current_id = kid_id;
    let mut seen = HashSet::new();
    for step in 0..PDF_REFERENCE_LIMIT {
        if !seen.insert(current_id) {
            return ResolvedKid::Unsupported(
                "PDF page tree /Kids entry contains a reference cycle".to_string(),
            );
        }
        match document.stored_object(current_id) {
            None | Some(Object::Null) => return ResolvedKid::InvalidNonDict,
            Some(Object::Dictionary(dict)) => {
                if step == 0 {
                    return ResolvedKid::Dictionary {
                        id: current_id,
                        dict,
                    };
                }
                return ResolvedKid::Unsupported(
                    "PDF page tree /Kids entry points through chained indirect references"
                        .to_string(),
                );
            }
            Some(Object::Reference(next_id)) => {
                current_id = *next_id;
            }
            Some(_) => return ResolvedKid::InvalidNonDict,
        }
    }
    ResolvedKid::Unsupported(
        "PDF page tree /Kids reference chain exceeded the dereference limit".to_string(),
    )
}

/// Resolves a branch's `/Kids` array while remembering whether the array lives
/// directly on `branch_id` (`None`) or inside an indirect object (`Some(id)`),
/// so inline-page real-spelling lookup stays anchored to the source container.
fn resolve_kids_with_owner<'a>(
    document: &'a Document,
    branch_dict: &'a Dictionary,
) -> std::result::Result<(Option<ObjectId>, &'a [Object]), String> {
    let raw = branch_dict
        .get(b"Kids")
        .map_err(|_| "PDF page tree branch is missing /Kids".to_string())?;
    let mut object = raw;
    let mut owner_id = None;
    let mut seen = HashSet::new();
    for _ in 0..PDF_REFERENCE_LIMIT {
        match object {
            Object::Array(items) => return Ok((owner_id, items.as_slice())),
            Object::Reference(next_id) => {
                if !seen.insert(*next_id) {
                    return Err("PDF page tree /Kids contains a reference cycle".to_string());
                }
                owner_id = Some(*next_id);
                object = document
                    .stored_object(*next_id)
                    .ok_or_else(|| "PDF page tree /Kids references a missing object".to_string())?;
            }
            _ => return Err("PDF page tree /Kids is not an array".to_string()),
        }
    }
    Err("PDF page tree /Kids reference chain exceeded the dereference limit".to_string())
}

fn read_branch_declared_count(
    document: &Document,
    branch_dict: &Dictionary,
) -> std::result::Result<u64, String> {
    page_tree_count(document, branch_dict).map_err(|error| error.to_string())
}

struct RepairPlanner<'a> {
    document: &'a Document,
    in_path: HashSet<ObjectId>,
    visited: HashSet<ObjectId>,
    next_object_number: u32,
    classes: Vec<PageTreeDamageClass>,
    expected_leaves: Vec<ObjectId>,
    updates: Vec<NodeRepairUpdate>,
    promoted_pages: Vec<PromotedInlinePage>,
    has_bad_parent: bool,
}

impl<'a> RepairPlanner<'a> {
    fn new(document: &'a Document) -> Self {
        let max_object_number = document
            .objects
            .keys()
            .map(|(number, _)| *number)
            .max()
            .unwrap_or(0)
            .max(document.max_id);
        Self {
            document,
            in_path: HashSet::new(),
            visited: HashSet::new(),
            next_object_number: max_object_number,
            classes: Vec::new(),
            expected_leaves: Vec::new(),
            updates: Vec::new(),
            promoted_pages: Vec::new(),
            has_bad_parent: false,
        }
    }

    fn record_class(&mut self, class: PageTreeDamageClass) {
        if !self.classes.contains(&class) {
            self.classes.push(class);
        }
    }

    fn allocate_fresh_id(&mut self) -> std::result::Result<ObjectId, String> {
        self.next_object_number = self
            .next_object_number
            .checked_add(1)
            .ok_or_else(|| "PDF object number overflow while promoting inline page".to_string())?;
        Ok((self.next_object_number, 0))
    }

    fn check_parent_linkage(&mut self, dict: &Dictionary, expected_parent: Option<ObjectId>) {
        match (expected_parent, dict.get(b"Parent").ok()) {
            (None, Some(_)) => {
                self.has_bad_parent = true;
            }
            (Some(parent_id), Some(parent_entry)) => {
                if parent_entry.as_reference().ok() != Some(parent_id) {
                    self.has_bad_parent = true;
                }
            }
            _ => {}
        }
    }

    fn visit_branch(
        &mut self,
        node_id: ObjectId,
        dict: &'a Dictionary,
        expected_parent: Option<ObjectId>,
        needs_type: bool,
        depth: usize,
    ) -> PlannerOutcome {
        if depth >= PAGE_TREE_DEPTH_LIMIT {
            return PlannerOutcome::Unsupported(
                "PDF page tree exceeded the structural depth limit".to_string(),
            );
        }
        if !self.in_path.insert(node_id) {
            return PlannerOutcome::Unsupported(
                "PDF page tree contains a reference cycle".to_string(),
            );
        }
        if !self.visited.insert(node_id) {
            self.in_path.remove(&node_id);
            return PlannerOutcome::Unsupported(
                "PDF page tree shares a node across multiple branches".to_string(),
            );
        }
        if self.visited.len() > MAX_PDF_OBJECTS {
            self.in_path.remove(&node_id);
            return PlannerOutcome::TooLarge(format!(
                "PDF page tree exceeds the {MAX_PDF_OBJECTS}-object admission ceiling"
            ));
        }

        self.check_parent_linkage(dict, expected_parent);

        let declared_count = match read_branch_declared_count(self.document, dict) {
            Ok(count) => count,
            Err(message) => {
                self.in_path.remove(&node_id);
                return PlannerOutcome::Unsupported(message);
            }
        };
        let (kids_owner, kids) = match resolve_kids_with_owner(self.document, dict) {
            Ok(resolved) => resolved,
            Err(message) => {
                self.in_path.remove(&node_id);
                return PlannerOutcome::Unsupported(message);
            }
        };

        let mut repaired_kids = Vec::with_capacity(kids.len());
        let mut repaired_kid_counts = Vec::with_capacity(kids.len());
        let mut kids_changed = false;
        let mut actual_count = 0_u64;

        for (kid_index, kid) in kids.iter().enumerate() {
            match kid {
                Object::Reference(kid_id) => match resolve_kid_reference(self.document, *kid_id) {
                    ResolvedKid::InvalidNonDict => {
                        self.record_class(PageTreeDamageClass::InvalidKid);
                        kids_changed = true;
                    }
                    ResolvedKid::Unsupported(message) => {
                        self.in_path.remove(&node_id);
                        return PlannerOutcome::Unsupported(message);
                    }
                    ResolvedKid::Dictionary {
                        id: resolved_id,
                        dict: kid_dict,
                    } => {
                        let outcome =
                            self.visit_indirect_kid(resolved_id, kid_dict, node_id, depth + 1);
                        let kid_count = match outcome {
                            PlannerOutcome::Ok(count) => count,
                            other => {
                                self.in_path.remove(&node_id);
                                return other;
                            }
                        };
                        actual_count = match actual_count.checked_add(kid_count) {
                            Some(sum) => sum,
                            None => {
                                self.in_path.remove(&node_id);
                                return PlannerOutcome::Unsupported(
                                    "PDF page tree page count overflow".to_string(),
                                );
                            }
                        };
                        repaired_kids.push(Object::Reference(resolved_id));
                        repaired_kid_counts.push(kid_count);
                    }
                },
                Object::Dictionary(inline_dict) => {
                    if depth + 1 >= PAGE_TREE_DEPTH_LIMIT {
                        self.in_path.remove(&node_id);
                        return PlannerOutcome::Unsupported(
                            "PDF page tree exceeded the structural depth limit".to_string(),
                        );
                    }
                    let inline_needs_type = match inline_dict.get(b"Type") {
                        Ok(Object::Name(name)) if name == b"Page" => {
                            if inline_dict.has(b"Kids") {
                                self.in_path.remove(&node_id);
                                return PlannerOutcome::Unsupported(
                                    "Inline page dictionary has contradictory /Kids entry"
                                        .to_string(),
                                );
                            }
                            false
                        }
                        Ok(_) => {
                            self.in_path.remove(&node_id);
                            return PlannerOutcome::Unsupported(
                                "Inline /Kids dictionary has unsupported /Type".to_string(),
                            );
                        }
                        Err(_) => {
                            if !is_recognizable_untyped_leaf(inline_dict) {
                                self.in_path.remove(&node_id);
                                return PlannerOutcome::Unsupported(
                                    "Inline /Kids dictionary is not a recognizable page"
                                        .to_string(),
                                );
                            }
                            true
                        }
                    };
                    if let Ok(parent_entry) = inline_dict.get(b"Parent") {
                        if parent_entry.as_reference().ok() != Some(node_id) {
                            self.in_path.remove(&node_id);
                            return PlannerOutcome::Unsupported(
                                "Inline page dictionary has mismatched /Parent".to_string(),
                            );
                        }
                    }
                    let new_id = match self.allocate_fresh_id() {
                        Ok(id) => id,
                        Err(message) => {
                            self.in_path.remove(&node_id);
                            return PlannerOutcome::Unsupported(message);
                        }
                    };
                    if self.expected_leaves.len() >= MAX_PATH_INPUT_PDF_PAGES {
                        self.in_path.remove(&node_id);
                        return PlannerOutcome::TooLarge(format!(
                            "PDF page count exceeds the {MAX_PATH_INPUT_PDF_PAGES}-page ceiling"
                        ));
                    }
                    let mut promoted = inline_dict.clone();
                    promoted.set("Parent", Object::Reference(node_id));
                    if inline_needs_type {
                        promoted.set("Type", Object::Name(b"Page".to_vec()));
                        self.record_class(PageTreeDamageClass::MissingType);
                    }
                    let (spelling_source_id, spelling_prefix) = match kids_owner {
                        Some(array_id) => {
                            let mut prefix = Vec::new();
                            path_index(&mut prefix, kid_index);
                            (array_id, prefix)
                        }
                        None => {
                            let mut prefix = Vec::new();
                            path_key(&mut prefix, b"Kids");
                            path_index(&mut prefix, kid_index);
                            (node_id, prefix)
                        }
                    };
                    self.promoted_pages.push(PromotedInlinePage {
                        new_id,
                        dictionary: promoted,
                        spelling_source_id,
                        spelling_prefix,
                    });
                    self.record_class(PageTreeDamageClass::DirectPage);
                    self.expected_leaves.push(new_id);
                    repaired_kids.push(Object::Reference(new_id));
                    repaired_kid_counts.push(1);
                    kids_changed = true;
                    actual_count = match actual_count.checked_add(1) {
                        Some(sum) => sum,
                        None => {
                            self.in_path.remove(&node_id);
                            return PlannerOutcome::Unsupported(
                                "PDF page tree page count overflow".to_string(),
                            );
                        }
                    };
                }
                _ => {
                    self.record_class(PageTreeDamageClass::InvalidKid);
                    kids_changed = true;
                }
            }
        }

        // Enforce the strict flat-count ordinal guard on the post-repair branch
        // shape so removing a kid or updating a count cannot create ambiguity.
        let flat_candidate =
            actual_count == u64::try_from(repaired_kid_counts.len()).unwrap_or(u64::MAX);
        let mut running = 0_u64;
        for (repaired_index, &kid_count) in repaired_kid_counts.iter().enumerate() {
            if flat_candidate && kid_count == 1 && running != repaired_index as u64 {
                self.in_path.remove(&node_id);
                return PlannerOutcome::Unsupported(format!(
                    "its counts place another page at {}",
                    running + 1
                ));
            }
            running = match running.checked_add(kid_count) {
                Some(sum) => sum,
                None => {
                    self.in_path.remove(&node_id);
                    return PlannerOutcome::Unsupported(
                        "PDF page tree page count overflow".to_string(),
                    );
                }
            };
        }

        let is_root = expected_parent.is_none();
        let mut count_changed = false;
        if actual_count != declared_count {
            if is_root {
                // Decision D-2: root undercount vetoes the entire plan, including mixed damage.
                if actual_count > declared_count {
                    self.in_path.remove(&node_id);
                    return PlannerOutcome::Unsupported(format!(
                        "PDF page tree root /Count ({declared_count}) is smaller than actual leaf count ({actual_count})"
                    ));
                }
                self.record_class(PageTreeDamageClass::CountOver);
                count_changed = true;
            } else {
                self.record_class(PageTreeDamageClass::CountSubtree);
                count_changed = true;
            }
        }

        if needs_type {
            self.record_class(PageTreeDamageClass::MissingType);
        }

        if needs_type || count_changed || kids_changed {
            let set_count = if count_changed {
                match i64::try_from(actual_count) {
                    Ok(value) => Some(value),
                    Err(_) => {
                        self.in_path.remove(&node_id);
                        return PlannerOutcome::Unsupported(
                            "PDF page tree /Count exceeds integer range".to_string(),
                        );
                    }
                }
            } else {
                None
            };
            self.updates.push(NodeRepairUpdate {
                node_id,
                set_type: needs_type.then_some(b"Pages".as_slice()),
                set_count,
                set_kids: kids_changed.then_some(repaired_kids),
            });
        }

        self.in_path.remove(&node_id);
        PlannerOutcome::Ok(actual_count)
    }

    fn visit_indirect_kid(
        &mut self,
        kid_id: ObjectId,
        kid_dict: &'a Dictionary,
        parent_id: ObjectId,
        depth: usize,
    ) -> PlannerOutcome {
        match kid_dict.get(b"Type") {
            Ok(Object::Name(name)) if name == b"Pages" => {
                self.visit_branch(kid_id, kid_dict, Some(parent_id), false, depth)
            }
            Ok(Object::Name(name)) if name == b"Page" => {
                if kid_dict.has(b"Kids") {
                    return PlannerOutcome::Unsupported(
                        "PDF /Page dictionary has contradictory /Kids entry".to_string(),
                    );
                }
                self.visit_leaf(kid_id, kid_dict, parent_id, false, depth)
            }
            Ok(Object::Name(other)) => PlannerOutcome::Unsupported(format!(
                "PDF page tree node has unsupported /Type /{}",
                String::from_utf8_lossy(other)
            )),
            Ok(_) => {
                PlannerOutcome::Unsupported("PDF page tree node /Type is not a name".to_string())
            }
            Err(_) => {
                let has_kids = kid_dict.has(b"Kids");
                let has_count = kid_dict.has(b"Count");
                if has_kids || has_count {
                    if has_kids && has_count && !has_any_key(kid_dict, PAGE_ONLY_KEYS) {
                        self.visit_branch(kid_id, kid_dict, Some(parent_id), true, depth)
                    } else {
                        PlannerOutcome::Unsupported(
                            "Untyped page-tree branch dictionary is ambiguous or incomplete"
                                .to_string(),
                        )
                    }
                } else if is_recognizable_untyped_leaf(kid_dict) {
                    self.visit_leaf(kid_id, kid_dict, parent_id, true, depth)
                } else {
                    PlannerOutcome::Unsupported("Untyped /Kids dictionary is ambiguous".to_string())
                }
            }
        }
    }

    fn visit_leaf(
        &mut self,
        page_id: ObjectId,
        dict: &'a Dictionary,
        parent_id: ObjectId,
        needs_type: bool,
        depth: usize,
    ) -> PlannerOutcome {
        if depth >= PAGE_TREE_DEPTH_LIMIT {
            return PlannerOutcome::Unsupported(
                "PDF page tree exceeded the structural depth limit".to_string(),
            );
        }
        if !self.in_path.insert(page_id) {
            return PlannerOutcome::Unsupported(
                "PDF page tree contains a reference cycle".to_string(),
            );
        }
        if !self.visited.insert(page_id) {
            self.in_path.remove(&page_id);
            return PlannerOutcome::Unsupported(
                "PDF page tree shares a node across multiple branches".to_string(),
            );
        }
        if self.visited.len() > MAX_PDF_OBJECTS {
            self.in_path.remove(&page_id);
            return PlannerOutcome::TooLarge(format!(
                "PDF page tree exceeds the {MAX_PDF_OBJECTS}-object admission ceiling"
            ));
        }
        if self.expected_leaves.len() >= MAX_PATH_INPUT_PDF_PAGES {
            self.in_path.remove(&page_id);
            return PlannerOutcome::TooLarge(format!(
                "PDF page count exceeds the {MAX_PATH_INPUT_PDF_PAGES}-page ceiling"
            ));
        }

        self.check_parent_linkage(dict, Some(parent_id));

        if needs_type {
            self.record_class(PageTreeDamageClass::MissingType);
            self.updates.push(NodeRepairUpdate {
                node_id: page_id,
                set_type: Some(b"Page"),
                set_count: None,
                set_kids: None,
            });
        }

        self.expected_leaves.push(page_id);
        self.in_path.remove(&page_id);
        PlannerOutcome::Ok(1)
    }
}

/// Classifies `document`'s page tree in a single bounded `/Kids`-order walk
/// without mutating anything.
pub(crate) fn plan_page_tree_repair(document: &Document) -> PageTreeRepairPlan {
    let Ok(root_id) = document.root_id() else {
        return PageTreeRepairPlan::Unsupported("PDF catalog /Root is missing".to_string());
    };
    let Ok(catalog) = document.dictionary(root_id) else {
        return PageTreeRepairPlan::Unsupported("PDF catalog is not a dictionary".to_string());
    };
    let Ok(root_pages_id) = catalog.get(b"Pages").and_then(Object::as_reference) else {
        return PageTreeRepairPlan::Unsupported(
            "PDF catalog /Pages must be an indirect reference".to_string(),
        );
    };
    let root_dict = match resolve_kid_reference(document, root_pages_id) {
        ResolvedKid::Dictionary { dict, .. } => dict,
        ResolvedKid::InvalidNonDict => {
            return PageTreeRepairPlan::Unsupported(
                "PDF catalog /Pages does not point to a dictionary".to_string(),
            );
        }
        ResolvedKid::Unsupported(message) => return PageTreeRepairPlan::Unsupported(message),
    };

    let root_needs_type = match root_dict.get(b"Type") {
        Ok(Object::Name(name)) if name == b"Pages" => false,
        Ok(Object::Name(other)) => {
            return PageTreeRepairPlan::Unsupported(format!(
                "PDF catalog /Pages has unsupported /Type /{}",
                String::from_utf8_lossy(other)
            ));
        }
        Ok(_) => {
            return PageTreeRepairPlan::Unsupported(
                "PDF catalog /Pages /Type is not a name".to_string(),
            );
        }
        Err(_) => {
            if root_dict.has(b"Kids")
                && root_dict.has(b"Count")
                && !has_any_key(root_dict, PAGE_ONLY_KEYS)
            {
                true
            } else {
                return PageTreeRepairPlan::Unsupported(
                    "Untyped catalog /Pages root is missing /Kids or /Count or has page keys"
                        .to_string(),
                );
            }
        }
    };

    let mut planner = RepairPlanner::new(document);
    let total_leaves =
        match planner.visit_branch(root_pages_id, root_dict, None, root_needs_type, 0) {
            PlannerOutcome::Ok(count) => count,
            PlannerOutcome::Unsupported(message) => {
                return PageTreeRepairPlan::Unsupported(message)
            }
            PlannerOutcome::TooLarge(message) => return PageTreeRepairPlan::TooLarge(message),
        };

    if planner.classes.is_empty() {
        if total_leaves == 0 {
            return PageTreeRepairPlan::Unsupported("PDF page tree lists no pages".to_string());
        }
        return match u32::try_from(total_leaves) {
            Ok(page_count) => PageTreeRepairPlan::Clean { page_count },
            Err(_) => PageTreeRepairPlan::TooLarge(
                "PDF page count exceeds the supported integer range".to_string(),
            ),
        };
    }

    if planner.has_bad_parent {
        return PageTreeRepairPlan::Unsupported(
            "PDF page tree has inconsistent /Parent linkage alongside page-tree damage".to_string(),
        );
    }

    PageTreeRepairPlan::Repairable(Box::new(PageTreeRepairActions {
        classes: planner.classes,
        expected_leaves: planner.expected_leaves,
        updates: planner.updates,
        promoted_pages: planner.promoted_pages,
    }))
}

/// Applies the native page-tree repair plan to `source` and passes the appended
/// incremental revision to `write`, validating the repaired tree and written
/// bytes before returning the final page count.
pub(crate) fn repair_page_tree_to_source<S: ByteSource>(
    source: S,
    len: u64,
    write: impl FnOnce(&[u8]) -> Result<Vec<u8>>,
) -> Result<u32> {
    let mut source_pdf = SourcePdf::open_append_base_for_repair(source, len)
        .map_err(|error| classify_pdf_load_error(error, "Failed to parse PDF structure"))?;
    let actions = match plan_page_tree_repair(&source_pdf.document) {
        PageTreeRepairPlan::Clean { page_count } => {
            let written = write(&[])?;
            if !written.is_empty() {
                return Err("No-op page-tree repair wrote unexpected bytes".into());
            }
            return Ok(page_count);
        }
        PageTreeRepairPlan::TooLarge(message) => {
            return Err(domain_error(NativeErrorCode::TooLarge, message));
        }
        PageTreeRepairPlan::Unsupported(message) => {
            return Err(domain_error(NativeErrorCode::InvalidRequest, message));
        }
        PageTreeRepairPlan::Repairable(actions) => actions,
    };

    if actions.expected_leaves.is_empty() {
        return Err(domain_error(
            NativeErrorCode::NoPages,
            "This PDF has no pages",
        ));
    }

    let mut budget = source_pdf.xref_budget();
    let mut incremental = source_pdf.take_append_base_unchecked()?;
    let mut promoted_spellings: HashMap<ObjectId, (ObjectId, Vec<u8>)> = HashMap::new();

    for promoted in actions.promoted_pages {
        incremental.new_document.max_id = incremental.new_document.max_id.max(promoted.new_id.0);
        incremental
            .new_document
            .set_object(promoted.new_id, Object::Dictionary(promoted.dictionary));
        promoted_spellings.insert(
            promoted.new_id,
            (promoted.spelling_source_id, promoted.spelling_prefix),
        );
    }

    for update in actions.updates {
        incremental.opt_clone_object_to_new_document(update.node_id)?;
        let dict = incremental
            .new_document
            .get_dictionary_mut(update.node_id)?;
        if let Some(type_name) = update.set_type {
            dict.set("Type", Object::Name(type_name.to_vec()));
        }
        if let Some(count) = update.set_count {
            dict.set("Count", Object::Integer(count));
        }
        if let Some(kids) = update.set_kids {
            dict.set("Kids", Object::Array(kids));
        }
    }

    // Validate the repaired overlay against the strict single-walk resolver and
    // verify exact leaf identities in order before serializing any bytes.
    {
        let view = AppendedRevision::from_documents(
            incremental.get_prev_documents(),
            &incremental.new_document,
        );
        let validated = PageTreeResolver::validated(&view)?;
        let actual_leaves = validated
            .validated_pages()
            .ok_or("Validated repaired page tree did not populate page list")?;
        if actual_leaves != actions.expected_leaves.as_slice() {
            return Err(domain_error(
                NativeErrorCode::InvalidRequest,
                "Repaired page tree leaf order does not match plan",
            ));
        }
    }

    incremental.new_document.version = incremental.get_prev_documents().version.clone();
    let revision =
        build_incremental_revision_with_spelling(&mut incremental, |id, path, value| {
            if let Some((source_id, prefix)) = promoted_spellings.get(&id) {
                source_pdf.spelling_prefixed(*source_id, prefix, path, value)
            } else {
                source_pdf.spelling(id, path, value)
            }
        })?;
    let expected_object_ids = collect_incremental_append_object_ids(&incremental);

    if len.checked_add(u64::try_from(revision.len())?).is_none() {
        return Err(domain_error(
            NativeErrorCode::TooLarge,
            "Repaired PDF output size overflow",
        ));
    }
    incremental.check_xref_budget(&mut budget, &revision, &expected_object_ids)?;

    let written = write(&revision)?;
    validate_incremental_append_bytes(
        &written,
        len,
        incremental.previous_xref_start(),
        &expected_object_ids,
    )?;

    Ok(u32::try_from(actions.expected_leaves.len())?)
}

/// CLI entry point for `repair-page-tree --input --output`: copies the input
/// range into an atomic staged output, appends the incremental page-tree
/// revision, validates the written revision, and publishes atomically.
pub(crate) fn write_repair_page_tree_path(input_path: &Path, output_path: &Path) -> Result<()> {
    if same_path(input_path, output_path) {
        return Err(domain_error(
            NativeErrorCode::InvalidRequest,
            "repair-page-tree requires a distinct --output path",
        ));
    }
    let (file, len) = open_source_file(input_path)?;
    let mut staged: Option<AtomicOutput> = None;
    repair_page_tree_to_source(&file, len, |revision| {
        let mut atomic = AtomicOutput::create(output_path).map_err(io_domain_error)?;
        {
            let output_file = atomic.file_mut().map_err(io_domain_error)?;
            copy_file_range(&file, len, output_file)?;
            output_file.write_all(revision).map_err(io_domain_error)?;
            output_file.flush().map_err(io_domain_error)?;
            output_file.sync_all().map_err(io_domain_error)?;
        }
        let mut readback = vec![0; revision.len()];
        if !revision.is_empty() {
            let output_file = atomic.file_mut().map_err(io_domain_error)?;
            output_file
                .seek(SeekFrom::Start(len))
                .map_err(io_domain_error)?;
            output_file
                .read_exact(&mut readback)
                .map_err(io_domain_error)?;
        }
        staged = Some(atomic);
        Ok(readback)
    })?;
    if let Some(atomic) = staged {
        atomic.publish().map_err(io_domain_error)?;
    }
    Ok(())
}

fn same_path(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn copy_file_range(source: &File, len: u64, dest: &mut File) -> Result<()> {
    let mut buffer = vec![0_u8; 256 * 1024];
    let mut offset = 0_u64;
    while offset < len {
        let remaining = len - offset;
        let to_read = usize::try_from(remaining.min(buffer.len() as u64)).unwrap_or(buffer.len());
        source
            .read_at(offset, &mut buffer[..to_read])
            .map_err(io_domain_error)?;
        dest.write_all(&buffer[..to_read])
            .map_err(io_domain_error)?;
        offset += to_read as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classic_pdf(objects: &[(u32, u16, &str)], free_ids: &[u32]) -> Vec<u8> {
        let mut pdf = b"%PDF-1.7\n%\xf0\xf1\xf2\xf3\n".to_vec();
        let max_num = objects
            .iter()
            .map(|(n, _, _)| *n)
            .chain(free_ids.iter().copied())
            .max()
            .unwrap_or(0);
        let mut entries: Vec<Option<(usize, u16)>> = vec![None; (max_num + 1) as usize];
        for &(num, gen, body) in objects {
            let offset = pdf.len();
            pdf.extend_from_slice(format!("{num} {gen} obj\n{body}\nendobj\n").as_bytes());
            entries[num as usize] = Some((offset, gen));
        }
        let xref_offset = pdf.len();
        let size = max_num + 1;
        pdf.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
        for num in 1..size {
            if free_ids.contains(&num) {
                pdf.extend_from_slice(b"0000000000 00001 f \n");
            } else if let Some((offset, gen)) = entries[num as usize] {
                pdf.extend_from_slice(format!("{offset:010} {gen:05} n \n").as_bytes());
            } else {
                pdf.extend_from_slice(b"0000000000 65535 f \n");
            }
        }
        pdf.extend_from_slice(
            format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n")
                .as_bytes(),
        );
        pdf
    }

    #[test]
    fn bytes_and_source_admission_match_path_for_page_tree_and_sole_freed_kid() {
        let sole_free = classic_pdf(
            &[
                (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
                (2, 0, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
            ],
            &[3],
        );
        let bytes_adm = append_admission_of_bytes(&sole_free).unwrap();
        let source_adm =
            append_admission_of_source(sole_free.as_slice(), sole_free.len() as u64).unwrap();
        assert!(matches!(
            bytes_adm,
            AppendAdmission::Repairable {
                kind: AppendRepairKind::PageTree,
                ..
            }
        ));
        assert_eq!(bytes_adm, source_adm);

        let err = repair_page_tree_to_source(sole_free.as_slice(), sole_free.len() as u64, |_| {
            panic!("zero-remaining-pages repair must not write any bytes")
        })
        .unwrap_err();
        assert_eq!(
            err.downcast_ref::<NativeError>().map(|e| e.code),
            Some(NativeErrorCode::NoPages)
        );
    }

    #[test]
    fn repair_page_tree_to_source_appends_valid_increment_for_bytes_source() {
        let count_over = classic_pdf(
            &[
                (1, 0, "<< /Type /Catalog /Pages 2 0 R >>"),
                (2, 0, "<< /Type /Pages /Kids [3 0 R] /Count 3 >>"),
                (
                    3,
                    0,
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Resources << >> >>",
                ),
            ],
            &[],
        );
        let mut combined = count_over.clone();
        let pages = repair_page_tree_to_source(
            count_over.as_slice(),
            count_over.len() as u64,
            |revision| {
                combined.extend_from_slice(revision);
                Ok(revision.to_vec())
            },
        )
        .unwrap();
        assert_eq!(pages, 1);
        assert_eq!(
            append_admission_of_bytes(&combined).unwrap(),
            AppendAdmission::Appendable
        );
    }
}
