//! The EVB MCP protocol core, one policy inventory for both servers (12.2).
//! `contract.json` is the source of truth for the MCP contract. Native
//! discovery and the embedded role are tailored here for the native clients.
//! Each capability is dispatched here or reported unavailable with a reason,
//! so a client can tell what this build does without trying it.
mod advertise;
pub mod bookmarks;
mod input;
mod markup;
pub(crate) use input::page_number;
mod pages;
mod schema;

use super::{
    http::Cancel,
    scope::{Binding, Turn},
    workspace::{Command, Kind, PageTextRead, TabView, Workspace, WorkspaceView},
};
use crate::search::Coverage;
use flate2::read::GzDecoder;
use serde_json::{Map, Value, json};
use std::sync::OnceLock;

const CONTRACT_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/mcp_contract.json.gz"));

const MAX_CHARS_PER_PAGE: usize = 6000;
const MAX_CHARS_CAP: usize = 30_000;
const DEFAULT_SEARCH_RESULTS: usize = 25;
const MAX_SEARCH_RESULTS: usize = 100;

/// Capabilities this build cannot run, each with the reason a client is given.
const UNAVAILABLE: &[(&str, &str)] = &[];

/// Read actions that never bring their tab to the front (`useAgentWorkspaceSnapshot` `passive`).
pub(crate) const PASSIVE: &[&str] = &[
    "document.capture_page_image",
    "ocr.status",
    "bookmarks.preview_tree",
    "page_labels.preview",
    "document.read_opening_page",
    "toc.read",
    "bookmarks.read",
    "annotation.list",
    "annotation.list_notes",
];

/// An embedded turn runs these only while its tab is the active one, so their dialog can show.
pub(crate) const DIALOG: &[&str] = &[
    "export.images",
    "export.multi_page_tiff",
    "page_ops.convert_to_pdf",
    "file.print",
];

/// An embedded turn runs these only while its tab is shown in a pane; it never takes the focus.
pub(crate) const VISUAL: &[&str] = &[
    "ui.close_popups",
    "ocr.open_popup",
    "annotation.open_note",
    "annotation.focus",
    "annotation.create_note",
    "annotation.select_tool",
    "page_ops.insert_pages",
    "file.save_as",
    "file.print_current_page",
];

fn unavailable(id: &str) -> Option<&'static str> {
    UNAVAILABLE
        .iter()
        .find(|(known, _)| *known == id)
        .map(|(_, reason)| *reason)
}

pub struct Contract {
    pub protocol_version: String,
    pub advertised: Value,
    pub instructions: String,
    pub tools: Vec<Value>,
    advertised_tools: Vec<Value>,
    pub internal_overrides: Map<String, Value>,
    pub assistant_tools: Vec<String>,
    pub resource_templates: Value,
    pub prompts: Vec<Value>,
    pub prompt_texts: Map<String, Value>,
    pub capabilities: Vec<Value>,
    pub role_prompt: String,
    pub pi_extension: String,
}

/// Explicit Next-only MCP input schema differences layered on top of Stable's `contract.json`,
/// so `contract.json` stays identical to what Stable generates.
pub(crate) fn apply_next_schema_additions(tools: &mut [Value], capabilities: &mut [Value]) {
    let char_offset = (
        "charOffset",
        json!({
            "type": "number",
            "description": "Zero-based character offset into each page text for continuing past maxCharsPerPage. Defaults to 0.",
        }),
    );
    let search_offset = (
        "offset",
        json!({
            "type": "number",
            "description": "Zero-based match offset for paginating past maxResults. Defaults to 0.",
        }),
    );

    let insert_prop = |schema: &mut Value, (key, spec): (&str, &Value)| {
        if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
            props.insert(key.to_owned(), spec.clone());
        }
    };

    fn bookmark_fields(schema: &mut Value) {
        if let Some(fields) = schema.get_mut("properties").and_then(Value::as_object_mut) {
            if fields.contains_key("pageYRatio") {
                fields.insert(
                    "printedPage".into(),
                    json!({"type":"string",
                    "description":"Exact current page label instead of page. Must be unique."}),
                );
            }
            for field in fields.values_mut() {
                if let Some(items) = field.get_mut("items") {
                    bookmark_fields(items);
                } else if field.get("properties").is_some() {
                    bookmark_fields(field);
                }
            }
        }
    }
    let extend = |id: &str, schema: &mut Value| match id {
        "document.read_pages" => {
            insert_prop(schema, (char_offset.0, &char_offset.1));
            insert_prop(
                schema,
                (
                    "edgesOnly",
                    &json!({"type":"boolean","description":"Return only the first 160 and last 40 characters per page to sample headings and folios."}),
                ),
            );
        }
        "document.search" => insert_prop(schema, (search_offset.0, &search_offset.1)),
        "bookmarks.read" => insert_prop(
            schema,
            (
                "summaryOnly",
                &json!({"type":"boolean","description":"Return counts, issues and revision without the tree."}),
            ),
        ),
        id if id.starts_with("bookmarks.") => bookmark_fields(schema),
        _ => {}
    };

    // Next runs three layouts, not every Tesseract mode, and a run can go back to Automatic.
    let offer_layouts = |schema: &mut Value| {
        if let Some(mode) = schema.pointer_mut("/properties/pageSegmentationMode") {
            *mode = json!({
                "type": "integer",
                "enum": [3, 6, 11],
                "description": "Optional page layout: 3 automatic, 6 one block of text, 11 scattered text. Defaults to the OCR popup current setting.",
            });
        }
    };

    let rotation = json!({
        "pages":{"type":"array","items":{"type":"integer","minimum":1},"description":"One-based PDF pages, without duplicates. Omit both pages and range to use selected thumbnails."},
        "range":{"type":"string","description":"One-based PDF pages or inclusive ranges such as 2-4,7. Use instead of pages."},
        "angle":{"type":"integer","enum":[90,180,270],"description":"Degrees to turn in the named direction, relative to each page. Default 90."}
    });
    let rotates = |id: &str| {
        matches!(
            id,
            "page_ops.rotate_cw_selected" | "page_ops.rotate_ccw_selected"
        )
    };
    // Keep the run branch for existing clients. New clients can use the read tool.
    if let Some(capture) = tools
        .iter()
        .find(|t| t["name"] == "evb_run_action")
        .and_then(|t| t["inputSchema"]["oneOf"].as_array())
        .and_then(|branches| {
            branches
                .iter()
                .find(|b| b["properties"]["id"]["const"] == "document.capture_page_image")
        })
        .cloned()
        && let Some(read) = tools.iter_mut().find(|t| t["name"] == "evb_read_action")
        && let Some(branches) = read["inputSchema"]["oneOf"].as_array_mut()
    {
        branches.push(capture);
    }
    for tool in tools {
        let Some(name) = tool.get("name").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        match name.as_str() {
            "evb_read_document_pages" => {
                if let Some(schema) = tool.get_mut("inputSchema") {
                    extend("document.read_pages", schema);
                }
            }
            "evb_search_document" | "evb_viewer_search_open_document" => {
                if let Some(schema) = tool.get_mut("inputSchema") {
                    insert_prop(schema, (search_offset.0, &search_offset.1));
                }
            }
            "evb_read_action" | "evb_run_action" => {
                if let Some(branches) = tool
                    .get_mut("inputSchema")
                    .and_then(|s| s.get_mut("oneOf"))
                    .and_then(Value::as_array_mut)
                {
                    for branch in branches {
                        let cap_id = branch
                            .pointer("/properties/id/const")
                            .and_then(Value::as_str);
                        let turn = cap_id.is_some_and(rotates);
                        let ocr = cap_id == Some("ocr.start");
                        if let Some(id) = cap_id.map(str::to_owned)
                            && let Some(schema) = branch.pointer_mut("/properties/input")
                        {
                            extend(&id, schema);
                        }
                        if turn {
                            branch["properties"]["input"]["properties"] = rotation.clone();
                        }
                        if ocr && let Some(schema) = branch.pointer_mut("/properties/input") {
                            offer_layouts(schema);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    for capability in capabilities {
        if capability["id"] == "document.capture_page_image" {
            capability["risk"] = "read".into();
            capability["title"] = "Capture PDF image".into();
            capability["summary"] =
                "Render a PDF page or normalized crop as PNG without changing the view.".into();
        }
        if capability["id"].as_str().is_some_and(rotates) {
            capability["inputSchema"]["properties"] = rotation.clone();
            capability["title"] = if capability["id"] == "page_ops.rotate_cw_selected" {
                "Rotate clockwise"
            } else {
                "Rotate counterclockwise"
            }
            .into();
            capability["summary"] = "Turn named PDF pages or ranges by a relative angle. Without a target, use selected thumbnails.".into();
        }
        if capability["id"] == "ocr.start"
            && let Some(schema) = capability.get_mut("inputSchema")
        {
            offer_layouts(schema);
        }
        if let Some(id) = capability["id"].as_str().map(str::to_owned)
            && let Some(schema) = capability.get_mut("inputSchema")
        {
            extend(&id, schema);
        }
    }
}

pub fn contract() -> &'static Contract {
    static CONTRACT: OnceLock<Contract> = OnceLock::new();
    CONTRACT.get_or_init(|| {
        let mut data: Value =
            serde_json::from_reader(GzDecoder::new(CONTRACT_GZ)).expect("valid MCP contract");
        let take = |data: &mut Value, key: &str| data[key].take();
        let mut tools: Vec<Value> =
            serde_json::from_value(take(&mut data, "tools")).unwrap_or_default();
        let mut capabilities: Vec<Value> =
            serde_json::from_value(take(&mut data, "capabilities")).unwrap_or_default();
        apply_next_schema_additions(&mut tools, &mut capabilities);
        Contract {
            protocol_version: take(&mut data, "protocolVersion")
                .as_str()
                .unwrap_or_default()
                .into(),
            advertised: take(&mut data, "capabilitiesAdvertised"),
            instructions: take(&mut data, "instructions")
                .as_str()
                .unwrap_or_default()
                .into(),
            advertised_tools: advertise::tools(&tools, &capabilities),
            tools,
            internal_overrides: serde_json::from_value(take(&mut data, "internalOverrides"))
                .unwrap_or_default(),
            assistant_tools: serde_json::from_value(take(&mut data, "assistantTools"))
                .unwrap_or_default(),
            resource_templates: take(&mut data, "resourceTemplates"),
            prompts: serde_json::from_value(take(&mut data, "prompts")).unwrap_or_default(),
            prompt_texts: serde_json::from_value(take(&mut data, "promptTexts"))
                .unwrap_or_default(),
            capabilities,
            role_prompt: include_str!("role.txt").trim().into(),
            pi_extension: take(&mut data, "piExtension")
                .as_str()
                .unwrap_or_default()
                .into(),
        }
    })
}

/// Writes whose complete meaning is the whole target artifact on one document/tab,
/// depending on no UI selection, current page, or undo/redo history.
pub(crate) fn can_settle_write(action: &str) -> bool {
    matches!(
        action,
        "file.save"
            | "bookmarks.apply_plan"
            | "bookmarks.set_tree"
            | "page_labels.set_ranges"
            | "page_labels.clear"
    )
}

pub(crate) fn capability_info(id: &str) -> Option<(&'static str, &'static str)> {
    let t = template(alias(id))?;
    t["id"].as_str().zip(t["risk"].as_str())
}

fn alias(id: &str) -> &str {
    match id {
        "document.screenshot_page" => "document.capture_page_image",
        "document.opening_page" | "opening_page.read" => "document.read_opening_page",
        "document.reset_opening_page" | "opening_page.clear" => "document.clear_opening_page",
        "opening_page.set" => "document.set_opening_page",
        "page_numbering.read" => "page_labels.read",
        "page_numbering.preview" => "page_labels.preview",
        "page_numbering.apply_plan" => "page_labels.apply_plan",
        "page_numbering.set_ranges" => "page_labels.set_ranges",
        "page_numbering.apply_range" => "page_labels.apply_range",
        "page_numbering.set_labels" => "page_labels.set_labels",
        "page_numbering.clear" => "page_labels.clear",
        "toc.preview_tree" => "bookmarks.preview_tree",
        "toc.apply_plan" => "bookmarks.apply_plan",
        "toc.set_tree" => "bookmarks.set_tree",
        "toc.add" => "bookmarks.add",
        "toc.add_batch" => "bookmarks.add_batch",
        "toc.update" => "bookmarks.update",
        "toc.delete" => "bookmarks.delete",
        "toc.delete_batch" => "bookmarks.delete_batch",
        "toc.set_style" => "bookmarks.set_style",
        "annotation.start_note_placement" => "annotation.create_note",
        "annotation.place_note" => "annotation.create_note_at_point",
        "annotation.set_tool" => "annotation.select_tool",
        "annotation.mark_text" => "annotation.create_text_markup",
        "annotation.draw_shape" => "annotation.create_shape",
        other => other,
    }
}

fn template(id: &str) -> Option<&'static Value> {
    contract().capabilities.iter().find(|c| c["id"] == id)
}

#[derive(Clone)]
pub struct Identity {
    pub name: String,
    pub title: String,
    pub app_name: String,
    pub version: String,
    pub is_packaged: bool,
    pub user_data_path: Option<String>,
    pub port: u16,
}

impl Identity {
    pub fn health(&self) -> Value {
        let c = contract();
        let mut resources = vec![json!("evb://workspace/current")];
        resources.extend(
            c.resource_templates
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| t["uriTemplate"].clone()),
        );
        json!({
            "ok": true, "name": self.name, "title": self.title, "appName": self.app_name,
            "version": self.version, "isPackaged": self.is_packaged,
            "userDataPath": self.user_data_path, "host": "127.0.0.1", "port": self.port,
            "tools": c.advertised_tools.iter().map(|t| t["name"].clone()).collect::<Vec<_>>(),
            "resources": resources,
            "prompts": c.prompts.iter().map(|p| p["name"].clone()).collect::<Vec<_>>(),
        })
    }
}

/// The authenticated request keeps its own revision even if a concurrent write
/// advances the same turn's binding for later requests.
#[derive(Clone)]
pub enum Caller {
    External,
    Internal(Turn),
}

const NO_TURN: &str = "No active assistant turn is bound to the internal EVB MCP session.";

impl Caller {
    fn kind(&self) -> &'static str {
        match self {
            Self::External => "external",
            Self::Internal(_) => "internal",
        }
    }

    fn ended(&self) -> bool {
        matches!(self, Self::Internal(turn) if turn.over())
    }

    fn binding(&self) -> Result<Option<Binding>, String> {
        match self {
            Self::External => Ok(None),
            Self::Internal(turn) => turn.binding().map(Some).ok_or_else(|| NO_TURN.into()),
        }
    }
}

pub struct Context<'a> {
    pub identity: &'a Identity,
    pub caller: Caller,
    pub workspace: &'a dyn Workspace,
    pub cancel: &'a Cancel,
}

pub fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn result_response(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn tool_result(mut data: Value) -> Value {
    // Capture already bounds PNG size and dimensions. Deliver its bytes once, as
    // an MCP image, so clients never have to interpret base64 as document text.
    if data["image"]["mimeType"] == "image/png"
        && let Some(page) = data["pageNumber"].as_u64()
        && let Some(bytes) = data["image"]["sizeBytes"].as_u64()
        && let Some(image) = data["image"].as_object_mut()
        && let Some(Value::String(png)) = image.remove("data")
    {
        let text = format!("PDF page {page} · PNG · {bytes} bytes");
        let mut result = json!({"content": [
            {"type": "text", "text": text},
            {"type": "image", "mimeType": "image/png"}
        ]});
        result["content"][1]["data"] = Value::String(png);
        result["structuredContent"] = data;
        return result;
    }

    let mut result =
        json!({"content": [{"type": "text", "text": data.to_string()}], "structuredContent": data});
    if result["structuredContent"]["ok"] == false {
        result["isError"] = json!(true);
    }
    result
}

fn tool_error(message: &str, params: &Value) -> Value {
    let data = json!({"code": "tool_execution_failed", "message": message,
        "capabilityId": params.get("id").and_then(Value::as_str)});
    json!({"content": [{"type": "text", "text": data.to_string()}], "isError": true, "structuredContent": data})
}

fn window_of(params: &Value) -> Option<u64> {
    let value = params.get("windowId")?;
    value.as_u64().or_else(|| {
        let n = value.as_f64()?;
        ((0.0..u64::MAX as f64).contains(&n) && n.fract() == 0.0).then_some(n as u64)
    })
}

fn tab_of(params: &Value) -> Option<String> {
    params
        .get("tabId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl Context<'_> {
    /// Check both ways a request can end while the workspace is reading.
    pub(super) fn check_live(&self) -> Result<(), String> {
        if self.cancel.is_cancelled() {
            return Err("MCP HTTP request was aborted.".into());
        }
        if self.caller.ended() {
            return Err(NO_TURN.into());
        }
        Ok(())
    }

    /// The window as this caller may see it.
    fn view(&self, window: Option<u64>) -> Result<WorkspaceView, String> {
        self.check_live()?;
        let result = match self.caller.binding()? {
            None => self.workspace.view(window, self.cancel)?,
            Some(binding) => {
                binding.check_window(window)?;
                let view = self.workspace.view(Some(binding.window), self.cancel)?;
                binding.check(&view)?;
                view.project(&binding.guard.tab_id)
            }
        };
        self.check_live()?;
        Ok(result)
    }

    fn target(&self, params: &Value) -> Result<(WorkspaceView, TabView), String> {
        let view = self.view(window_of(params))?;
        let id = tab_of(params)
            .or_else(|| view.active_tab.clone())
            .ok_or("No active tab is available.")?;
        if let Some(binding) = self.caller.binding()? {
            binding.check_tab_id(Some(&id))?;
        }
        let tab = view
            .tab(&id)
            .cloned()
            .ok_or_else(|| format!("Tab {id} is not open."))?;
        Ok((view, tab))
    }

    /// Runs an effect guarded by the document it was planned against. An
    /// embedded turn follows its own change. One the user made meanwhile
    /// refuses the turn's next change once, and that refusal, which tells the
    /// turn of it, lets the turn follow it too.
    fn run(
        &self,
        (view, tab): (WorkspaceView, TabView),
        command: Command,
    ) -> Result<Value, String> {
        let mut binding = self.caller.binding()?;
        if let Some(binding) = &mut binding {
            binding.check_window(Some(view.window))?;
            binding.check_tab_id(Some(&tab.tab_id))?;
            binding.check_tab_id(command.tab())?;
            // Save starts with the current text, then keeps it through approval.
            if matches!(command, Command::Save { .. }) {
                binding.guard = tab.guard();
            } else if let Caller::Internal(turn) = &self.caller
                && let Some(guard) = turn.guard()
            {
                binding.guard = guard.clone();
            }
        }
        let command = match command {
            Command::Save { tab_id: None } => Command::Save {
                tab_id: Some(tab.tab_id.clone()),
            },
            Command::GoToPage { tab_id: None, page } => Command::GoToPage {
                tab_id: Some(tab.tab_id.clone()),
                page,
            },
            command => command,
        };
        let guard = binding
            .as_ref()
            .map_or_else(|| tab.guard(), |b| b.guard.clone());
        let edits = command.edits();
        let mut turn = match &self.caller {
            Caller::Internal(turn) => turn.clone(),
            Caller::External => Turn::default(),
        };
        if let Some(binding) = &binding {
            turn.prepared(
                &binding.guard.tab_id,
                binding.guard.instance,
                binding.guard.content.clone(),
            );
        }
        let outcome =
            self.workspace
                .run(Some(view.window), command, Some(guard), &turn, self.cancel);
        if edits && let Some(binding) = &binding {
            let successor = match &outcome {
                Ok(outcome) => &outcome.successor,
                Err(failure) => &failure.successor,
            };
            if let Some(successor) = successor {
                turn.adopt(binding, successor);
            }
        }
        let mut result = outcome.map_err(|failure| failure.message)?.result;
        if let Some(binding) = &binding
            && result.get("activeTabId").is_some()
        {
            result["activeTabId"] = binding.guard.tab_id.clone().into();
        }
        self.check_live()?;
        Ok(result)
    }

    /// A capability of the tab's view: guarded, run on the UI thread, answered as `runCommand` does.
    fn tab_action(
        &self,
        target: (WorkspaceView, TabView),
        id: &str,
        input: Value,
        dry_run: bool,
    ) -> Result<Value, String> {
        if target.1.kind == Kind::Djvu && template(id).is_some_and(is_mutation) {
            require_pdf(&target.1)?;
        }
        let tab_id = target.1.tab_id.clone();
        self.run(
            target,
            Command::Action {
                tab_id: Some(tab_id),
                id: id.into(),
                input,
                dry_run,
                scoped: matches!(self.caller, Caller::Internal(_)),
                edits: !template(id)
                    .is_some_and(|t| matches!(t["risk"].as_str(), Some("read" | "navigate"))),
            },
        )
    }

    /// Finds the text a markup covers on its page, then adds the markup over exactly those quads.
    fn text_markup(&self, params: &Value, mut input: Value) -> Result<Value, String> {
        let id = "annotation.create_text_markup";
        let (view, tab) = self.target(params)?;
        require_pdf(&tab)?;
        let object = input.as_object().cloned().unwrap_or_default();
        let total = tab.total_pages.unwrap_or(0);
        let page = input::page_number(
            input::number(&object, "page")
                .or_else(|| input::number(&object, "pageNumber"))
                .or(tab.current_page.map(|p| p as f64)),
            total,
            id,
        )?;
        let text = ["text", "query", "selectionText"]
            .iter()
            .find_map(|k| input::string(&object, k))
            .ok_or("annotation.create_text_markup requires input.text.")?
            .to_owned();
        let flag =
            |a: &str, b: &str| input::boolean(&object, a).or_else(|| input::boolean(&object, b));
        let occurrence = object
            .get("occurrence")
            .and_then(Value::as_u64)
            .unwrap_or(1) as usize;
        let query = crate::search::Query {
            text: text.trim().to_owned(),
            match_case: flag("caseSensitive", "matchCase") == Some(true),
            whole_word: input::boolean(&object, "wholeWord") == Some(true),
            use_regex: false,
        };
        query.admissible().map_err(query_error)?;
        let index = occurrence - 1;
        let results = self.workspace.search(
            &tab,
            query,
            Some(&[page as u32]),
            index..occurrence,
            self.cancel,
        )?;
        self.check_live()?;
        let missing =
            || format!("{id} could not find occurrence {occurrence} of \"{text}\" on page {page}.");
        let hit = results
            .results
            .first()
            .filter(|hit| u64::from(hit.page_number) == page && hit.page_match_index == index)
            .ok_or_else(missing)?;
        let data = self.workspace.read_page_data(&tab, page, self.cancel)?;
        self.check_live()?;
        let found = markup::place(data, hit)?.ok_or_else(missing)?;
        input["page"] = page.into();
        input["occurrence"] = occurrence.into();
        input["quads"] = json!(found.quads);
        input["matchedText"] = found.text.into();
        // The quads belong to this snapshot. Resolving the tab again would
        // give an external caller a fresh guard for stale coordinates.
        self.tab_action((view, tab), id, input, false)
    }

    /// `inspectAgentDocumentText`: the searchable text of every page, at the tab's revision.
    fn inspect_text(&self, params: &Value) -> Result<Value, String> {
        let (_, tab) = self.target(params)?;
        require_readable_document(&tab)?;
        let total = tab.total_pages.unwrap_or(0);
        let mut coverage = Coverage::default();
        let mut unavailable = Vec::new();
        for first in (1..=total).step_by(pages::MAX_PAGES) {
            let chunk: Vec<_> = (first..=total).take(pages::MAX_PAGES).collect();
            let texts = self.workspace.read_pages(&tab, &chunk, self.cancel)?;
            record_pages(&mut coverage, &mut unavailable, &texts);
            self.check_live()?;
        }
        let mut status = text_status(&coverage, None, &unavailable);
        let check = (total > 0 && tab.kind == Kind::Pdf)
            .then(|| self.workspace.needs_ocr(&tab, self.cancel));
        let recommendations = match check {
            Some(Ok(true)) => vec![
                json!({"id": "ocr_all_pages", "title": "OCR pages without usable text",
                "reason": "OCR can recover text from page images, even when a page already has a searchable stamp or label. Use missing-only to preserve usable text.",
                "toolName": "ocr.start"}),
            ],
            Some(Err(_)) => {
                status["recommendation"] = "The check for pages needing OCR is unavailable.".into();
                Vec::new()
            }
            Some(Ok(false)) | None => Vec::new(),
        };
        self.check_live()?;
        let mut response = json!({
            "tabId": tab.tab_id, "fileName": tab.file_name,
            "textStatus": status,
            "recommendations": recommendations,
        });
        add_read_paths(&tab, &mut response);
        Ok(response)
    }

    fn page_labels(&self, params: &Value) -> Result<Value, String> {
        let (_, tab) = self.target(params)?;
        require_pdf(&tab)?;
        let (Some(labels), Some(total)) = (tab.page_labels, tab.total_pages.filter(|n| *n > 0))
        else {
            return Err(format!("Page labels are not ready for tab {}.", tab.tab_id));
        };
        let snapshot = labels.agent_snapshot(total as usize);
        self.check_live()?;
        Ok(snapshot)
    }

    fn read_pages(&self, params: &Value) -> Result<Value, String> {
        let (_, tab) = self.target(params)?;
        require_readable_document(&tab)?;
        let plan = pages::plan_read(
            params.as_object().unwrap_or(&Map::new()),
            tab.current_page.or(tab.total_pages.map(|_| 1)),
            tab.total_pages,
        )?;
        let max = params
            .get("maxCharsPerPage")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 1.0)
            .map_or(MAX_CHARS_PER_PAGE, |n| (n as usize).min(MAX_CHARS_CAP));
        let char_offset = params
            .get("charOffset")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.0)
            .map_or(0, |n| n.trunc() as usize);
        let texts = self.workspace.read_pages(&tab, &plan.pages, self.cancel)?;
        self.check_live()?;
        let mut coverage = Coverage::default();
        let mut unavailable = Vec::new();
        record_pages(&mut coverage, &mut unavailable, &texts);
        let text_status = text_status(&coverage, Some(&plan.pages), &unavailable);
        let mut result = Map::new();
        result.insert("tabId".into(), tab.tab_id.clone().into());
        result.insert(
            "pages".into(),
            texts
                .into_iter()
                .map(|entry| {
                    let chars = entry.text.chars().count();
                    if params["edgesOnly"] == true {
                        let first: String = entry.text.chars().take(160).collect();
                        let last: String = entry.text.chars().skip(chars.saturating_sub(40).max(160)).collect();
                        return json!({"page":entry.page,"first":first,"last":last,
                            "incomplete":entry.incomplete_text || entry.text_unavailable});
                    }
                    let start = char_offset.min(chars);
                    let has_text = !entry.text.trim().is_empty();
                    let slice: String = entry.text.chars().skip(start).take(max).collect();
                    let returned_chars = slice.chars().count();
                    let next_offset = start.saturating_add(returned_chars);
                    let truncated = next_offset < chars;
                    let mut page = json!({
                        "page": entry.page,
                        "text": slice,
                        "textLength": chars,
                        "charCount": chars,
                        "charOffset": start,
                        "returnedChars": returned_chars,
                        "nextCharOffset": if truncated { Value::from(next_offset) } else { Value::Null },
                        "truncated": truncated,
                        "hasText": has_text,
                    });
                    if entry.text_unavailable {
                        page["textUnavailable"] = true.into();
                    }
                    if entry.incomplete_text {
                        page["incompleteText"] = true.into();
                    }
                    page
                })
                .collect::<Vec<_>>()
                .into(),
        );
        result.insert("textStatus".into(), text_status);
        result.extend(plan.fields);
        Ok(Value::Object(result))
    }

    fn search(&self, params: &Value) -> Result<Value, String> {
        let (_, tab) = self.target(params)?;
        require_readable_document(&tab)?;
        let query = params
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .ok_or("query is required.")?
            .to_owned();
        let match_case = params.get("matchCase") == Some(&Value::Bool(true));
        let whole_word = params.get("wholeWord") == Some(&Value::Bool(true));
        let use_regex = params.get("useRegex") == Some(&Value::Bool(true));
        let search_query = crate::search::Query {
            text: query.clone(),
            match_case,
            whole_word,
            use_regex,
        };
        search_query.admissible().map_err(query_error)?;
        let limit = params
            .get("maxResults")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 1.0)
            .map_or(DEFAULT_SEARCH_RESULTS, |n| {
                (n.trunc() as usize).clamp(1, MAX_SEARCH_RESULTS)
            });
        let result_offset = params
            .get("offset")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.0)
            .map_or(0, |n| n.trunc() as usize);
        let scope =
            pages::search_pages(params.as_object().unwrap_or(&Map::new()), tab.total_pages)?;
        let scoped_pages: Option<Vec<u32>> =
            (!scope.is_empty()).then(|| scope.iter().map(|&p| p as u32).collect());
        let window = self.workspace.search(
            &tab,
            search_query,
            scoped_pages.as_deref(),
            result_offset..result_offset.saturating_add(limit),
            self.cancel,
        )?;
        self.check_live()?;
        let tool_truncated = window.results.len() > limit;
        let results: Vec<Value> = window
            .results
            .into_iter()
            .take(limit)
            .map(|hit| {
                let mut result = json!({
                    "pageNumber": hit.page_number,
                    "pageMatchIndex": hit.page_match_index,
                    "matchIndex": hit.match_index,
                    "startOffset": hit.start_offset,
                    "endOffset": hit.end_offset,
                    "excerpt": {
                        "prefix": hit.excerpt.prefix,
                        "suffix": hit.excerpt.suffix,
                        "before": crate::search::text::joined(&hit.excerpt.before),
                        "match": crate::search::text::joined(&hit.excerpt.matched),
                        "after": crate::search::text::joined(&hit.excerpt.after),
                    },
                });
                if !use_regex {
                    result["occurrence"] = (hit.page_match_index + 1).into();
                }
                result
            })
            .collect();
        let mut options = json!({
            "matchCase": match_case,
            "wholeWord": whole_word,
            "useRegex": use_regex,
        });
        if let Some(pages) = &scoped_pages {
            options["pages"] = json!(pages);
        }
        let mut response = json!({
            "tabId": tab.tab_id,
            "fileName": tab.file_name,
            "query": query,
            "options": options,
            "results": results,
            "returnedResults": results.len(),
            "totalAvailableResults": window.total_available,
            "offset": result_offset,
            "nextOffset": tool_truncated.then(|| result_offset + results.len()),
            "truncated": window.truncated || tool_truncated,
            "searchTruncated": window.truncated,
            "toolTruncated": tool_truncated,
        });
        add_read_paths(&tab, &mut response);
        if let Some(coverage) = &window.coverage {
            response["textStatus"] = text_status(coverage, None, &[]);
        }
        Ok(response)
    }
}

fn add_read_paths(tab: &TabView, response: &mut Value) {
    let path = json!(tab.path.as_ref().map(|p| p.to_string_lossy()));
    response["originalPath"] = path.clone();
    response["requestedPath"] = path.clone();
    if tab.kind == Kind::Pdf && !tab.picture_source {
        response["resolvedPdfPath"] = path;
    }
}

fn record_pages(coverage: &mut Coverage, unavailable: &mut Vec<u64>, pages: &[PageTextRead]) {
    for entry in pages {
        if entry.text_unavailable {
            unavailable.push(entry.page);
        }
        coverage.incomplete_text |= entry.incomplete_text || entry.text_unavailable;
        if !entry.text.trim().is_empty() {
            coverage.pages_written += 1;
        } else if coverage.missing_text_page_sample.len() < 80 {
            coverage.missing_text_page_sample.push(entry.page as u32);
        }
    }
    coverage.pages_scanned += pages.len() as u32;
    coverage.page_count = coverage.pages_scanned;
}

fn text_status(c: &Coverage, requested: Option<&[u64]>, unavailable: &[u64]) -> Value {
    let total = c.page_count;
    let scanned = c.pages_scanned.min(total);
    let written = c.pages_written.min(scanned);
    let complete = !c.truncated && c.pages_scanned >= total;
    let status = match (total, written) {
        (0, _) => "unknown",
        (_, 0) => "none",
        (t, w) if complete && t == w && !c.incomplete_text => "complete",
        _ => "partial",
    };
    let mut result = json!({
        "status": status, "textPageCount": written, "missingTextPageSample": c.missing_text_page_sample,
        "coverage": if total > 0 { f64::from(written) / f64::from(total) } else { 0.0 },
    });
    if c.incomplete_text {
        result["incompleteText"] = true.into();
    }
    if let Some(pages) = requested {
        result["coverageScope"] = "requested-pages".into();
        result["inspectedPages"] = json!(pages);
        result["missingTextPages"] = json!(c.missing_text_page_sample);
        result["recommendation"] = "This is a bounded page probe. Treat it as local evidence, not full-document OCR coverage.".into();
        if !unavailable.is_empty() {
            result["unavailableTextPages"] = json!(unavailable);
        }
    } else {
        result["coverageScope"] = "document".into();
        result["pageCount"] = total.into();
        result["missingTextPageCount"] = (scanned - written).into();
        result["scanComplete"] = complete.into();
        result["pagesScanned"] = c.pages_scanned.into();
        if !unavailable.is_empty() {
            result["unavailableTextPageCount"] = unavailable.len().into();
            result["unavailableTextPageSample"] = json!(&unavailable[..unavailable.len().min(80)]);
        }
    }
    result
}

fn query_error(key: &str) -> &str {
    match key {
        "searchResults.queryTooLong" => "Search query is too long.",
        "searchResults.invalidRegex" => "Invalid regular expression.",
        "searchResults.regexTooComplex" => "Regular expression is too complex.",
        other => other,
    }
}

fn require_readable_document(tab: &TabView) -> Result<(), String> {
    match tab.kind {
        Kind::Pdf | Kind::Djvu if tab.path.is_some() => Ok(()),
        Kind::Pdf | Kind::Djvu => Err(format!(
            "Tab {} does not expose a readable document path yet.",
            tab.tab_id
        )),
        Kind::Empty => Err(format!(
            "Tab {} is an empty document; open a PDF or DjVu document first.",
            tab.tab_id
        )),
    }
}

fn require_pdf(tab: &TabView) -> Result<(), String> {
    match tab.kind {
        Kind::Pdf if tab.path.is_some() => Ok(()),
        Kind::Pdf => Err(format!(
            "Tab {} does not expose a readable PDF path yet.",
            tab.tab_id
        )),
        _ => Err(format!(
            "Tab {} is a {} document; convert/open it as PDF first.",
            tab.tab_id,
            if tab.kind == Kind::Djvu {
                "djvu"
            } else {
                "empty"
            }
        )),
    }
}

fn is_mutation(template: &Value) -> bool {
    matches!(template["risk"].as_str(), Some("write" | "destructive"))
}

fn availability(template: &Value, tab: Option<&TabView>) -> Value {
    let id = template["id"].as_str().unwrap_or_default();
    let kind = template["availabilityKind"].as_str().unwrap_or_default();
    if let Some(reason) = unavailable(id) {
        return json!({"available": false, "reason": reason});
    }
    if kind == "always" {
        return json!({"available": true});
    }
    let Some(tab) = tab else {
        return json!({"available": false, "reason": "No target tab is available."});
    };
    let djvu_readable = matches!(
        id,
        "document.inspect_text" | "document.read_pages" | "document.search"
    );
    let reason = if !tab.has_document() {
        Some(format!(
            "Tab {} does not have an open document.",
            tab.tab_id
        ))
    } else if (kind.contains("pdf") || (tab.kind == Kind::Djvu && is_mutation(template)))
        && let Err(reason) = if djvu_readable {
            require_readable_document(tab)
        } else {
            require_pdf(tab)
        }
    {
        Some(reason)
    } else if kind.starts_with("renderer") && tab.opening {
        Some(format!(
            "Workspace for tab {} is not attached yet.",
            tab.tab_id
        ))
    } else {
        None
    };
    reason.map_or_else(
        || json!({"available": true}),
        |reason| json!({"available": false, "reason": reason}),
    )
}

fn descriptor(template: &Value, tab: Option<&TabView>, full: bool) -> Value {
    let mut d = Map::new();
    for key in ["id", "domain", "title", "summary", "risk"] {
        d.insert(key.into(), template[key].clone());
    }
    if full {
        d.insert("inputSchema".into(), template["inputSchema"].clone());
        if let Some(output) = template.get("outputSchema") {
            d.insert("outputSchema".into(), output.clone());
        }
        d.insert("policy".into(), template["policy"].clone());
        if let Some(r) = template.get("resourceTemplates") {
            d.insert("resourceTemplates".into(), r.clone());
        }
    } else {
        d.insert("policy".into(), template["policy"].clone());
    }
    d.insert("availability".into(), availability(template, tab));
    if !full {
        d.insert("hasInputSchema".into(), true.into());
        d.insert(
            "hasOutputSchema".into(),
            template.get("outputSchema").is_some().into(),
        );
        d.insert(
            "hasResourceTemplates".into(),
            template.get("resourceTemplates").is_some().into(),
        );
    }
    Value::Object(d)
}

fn open_documents(view: &WorkspaceView) -> Value {
    let documents: Vec<Value> = view
        .tabs
        .iter()
        .filter(|t| t.has_document())
        .map(|t| {
            let tab = t.to_json();
            json!({"tabId": tab["tabId"], "paneId": tab["paneId"],
                "isActive": view.active_tab.as_deref() == Some(&t.tab_id),
                "fileName": tab["fileName"], "originalPath": tab["originalPath"], "kind": tab["kind"],
                "currentPage": tab["currentPage"], "totalPages": tab["totalPages"],
                "isDirty": tab["isDirty"], "readiness": tab["readiness"]})
        })
        .collect();
    let snapshot = view.to_json();
    json!({
        "workspaceMode": snapshot["summary"]["mode"],
        "hasOpenDocument": !documents.is_empty(),
        "documentCount": documents.len(),
        "activePaneId": view.active_pane,
        "activeTabId": view.active_tab,
        "activeDocument": documents.iter().find(|d| d["isActive"] == true).cloned(),
        "documents": documents,
        "recentFilesResolved": true,
        "recentFileCount": view.recent.len(),
        "recentFiles": snapshot["recentFiles"],
        "panes": snapshot["panes"],
    })
}

fn readiness(view: &WorkspaceView, tab: Option<String>) -> Value {
    let snapshot = view.to_json();
    let tabs: Vec<Value> = snapshot["tabs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| tab.as_deref().is_none_or(|id| t["tabId"] == id))
        .cloned()
        .collect();
    json!({"activePaneId": view.active_pane, "activeTabId": view.active_tab, "tabs": tabs})
}

fn normalize_position(input: &mut Value, key: &str) -> Result<(), String> {
    let Some(value) = input.get_mut(key) else {
        return Ok(());
    };
    let number = value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse::<u64>().ok().map(|n| n as f64));
    let Some(n) =
        number.filter(|n| n.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(n))
    else {
        return Err(format!("{key} must be a positive whole number."));
    };
    *value = (n as u64).into();
    Ok(())
}

fn page_param(params: &Value) -> Result<u64, String> {
    params["page"]
        .as_u64()
        .ok_or_else(|| "page must be a positive whole number.".into())
}

fn run_action(params: &Value, cx: &Context, read_only: bool) -> Result<Value, String> {
    let requested = params["id"].as_str().map(str::trim).unwrap_or_default();
    let id = alias(requested);
    let template = template(id).ok_or_else(|| format!("Unknown EVB capability: {requested}"))?;
    let risk = template["risk"].as_str().unwrap_or_default();
    if read_only && risk != "read" {
        return Err(format!(
            "Capability {id} is {risk}; use evb_run_action for non-read capabilities."
        ));
    }
    match template["policy"][cx.caller.kind()].as_str() {
        Some("allow") => {}
        Some("confirm") => {
            return Err(format!(
                "Capability {id} requires explicit user confirmation for {} MCP callers.",
                cx.caller.kind()
            ));
        }
        _ => {
            return Err(format!(
                "Capability {id} is not allowed for {} MCP callers.",
                cx.caller.kind()
            ));
        }
    }
    let input = params.get("input").cloned().unwrap_or_else(|| json!({}));
    let mut action = input.clone();
    if let Some(object) = action.as_object_mut() {
        for key in ["tabId", "windowId"] {
            if let Some(value) = params.get(key) {
                object.insert(key.into(), value.clone());
            }
        }
    }
    let dry_run = params.get("dryRun") == Some(&Value::Bool(true));
    if let Some(reason) = unavailable(id) {
        return Err(format!("Capability {id} is unavailable: {reason}"));
    }
    if dry_run && id == "view.go_to_page" {
        let (_, tab) = cx.target(&action)?;
        return Ok(json!({
            "actionId": id,
            "dryRun": true,
            "wouldRun": true,
            "targetTabId": tab.tab_id,
            "page": page_param(&action)?,
        }));
    }
    match id {
        "workspace.snapshot" => Ok(cx.view(window_of(&action))?.to_json()),
        "document.open_documents" => Ok(open_documents(&cx.view(window_of(&action))?)),
        "document.readiness" => Ok(readiness(&cx.view(window_of(&action))?, tab_of(&action))),
        "document.inspect_text" => cx.inspect_text(&action),
        "document.search" => cx.search(&action),
        "document.read_pages" => cx.read_pages(&action),
        "page_labels.read" => cx.page_labels(&action),
        "view.activate_tab" => {
            let tab_id = tab_of(&action).ok_or("tabId is required.")?;
            let target = cx.target(&action)?;
            if dry_run {
                return Ok(json!({
                    "actionId": id,
                    "dryRun": true,
                    "wouldRun": true,
                    "targetTabId": target.1.tab_id,
                }));
            }
            cx.run(target, Command::ActivateTab { tab_id })
        }
        "view.go_to_page" => {
            let page = page_param(&action)?;
            cx.run(
                cx.target(&action)?,
                Command::GoToPage {
                    tab_id: tab_of(&action),
                    page,
                },
            )
        }
        "file.save" => {
            let target = cx.target(&action)?;
            if target.1.kind == Kind::Djvu {
                require_pdf(&target.1)?;
            }
            if dry_run {
                return Ok(
                    json!({"actionId": id, "dryRun": true, "wouldRun": target.1.has_document(), "targetTabId": target.1.tab_id}),
                );
            }
            cx.run(
                target,
                Command::Save {
                    tab_id: tab_of(&action),
                },
            )
        }
        "annotation.create_text_markup" if !dry_run => cx.text_markup(&action, input),
        _ if id.starts_with("bookmarks.") => {
            let target = cx.target(&action)?;
            let tab = target.1.clone();
            if tab.kind == Kind::Djvu && is_mutation(template) {
                require_pdf(&tab)?;
            }
            let mut input = input;
            bookmarks::resolve(&mut input, &tab)?;
            let summary = input["summaryOnly"] == true;
            let mut result = cx.tab_action(target, id, input, dry_run)?;
            if summary && id == "bookmarks.read" {
                if let Some(fields) = result.as_object_mut() {
                    fields.remove("flat");
                    fields.remove("bookmarks");
                }
            } else if !dry_run
                && matches!(
                    id,
                    "bookmarks.preview_tree" | "bookmarks.apply_plan" | "bookmarks.set_tree"
                )
            {
                bookmarks::check_targets(&mut result, &tab, cx);
                cx.check_live()?;
            }
            Ok(result)
        }
        _ => cx.tab_action(cx.target(&action)?, id, input, dry_run),
    }
}

fn read_resource(params: &Value, cx: &Context) -> Result<Value, String> {
    let uri = params
        .get("uri")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .ok_or("uri is required.")?;
    let window = window_of(params);
    let rest = uri
        .strip_prefix("evb://")
        .ok_or_else(|| format!("Invalid EVB resource URI: {uri}"))?;
    let parts: Vec<String> = rest
        .split('/')
        .map(decode)
        .collect::<Result<_, _>>()
        .map_err(|()| format!("Invalid EVB resource URI: {uri}"))?;
    let text = |mime: &str, text: String| json!({"contents": [{"uri": uri, "mimeType": mime, "text": text}]});
    match parts.as_slice() {
        [host, current] if host == "workspace" && current == "current" => {
            let snapshot = cx.view(window)?.to_json();
            Ok(text(
                "application/json",
                serde_json::to_string_pretty(&snapshot).unwrap_or_default(),
            ))
        }
        [host, tab, kind, rest @ ..] if host == "document" => {
            let mut target = json!({"tabId": tab});
            if let Some(window) = window {
                target["windowId"] = window.into();
            }
            match (kind.as_str(), rest) {
                ("page", [page]) => {
                    let page = page
                        .parse::<u64>()
                        .ok()
                        .filter(|&p| p >= 1)
                        .ok_or_else(|| format!("Invalid EVB document page resource URI: {uri}"))?;
                    let (_, tab) = cx.target(&target)?;
                    require_readable_document(&tab)?;
                    if let Some(total) = tab.total_pages
                        && page > total
                    {
                        return Err(format!(
                            "Page {page} is outside the document's 1-{total} page range."
                        ));
                    }
                    target["pages"] = json!([page]);
                    let result = cx.read_pages(&target)?;
                    let page_data = &result["pages"][0];
                    if page_data["textUnavailable"] == true {
                        return Err(format!("Page {page} text could not be read."));
                    }
                    let mut body = page_data["text"].as_str().unwrap_or_default().to_owned();
                    if page_data["truncated"] == true
                        && let Some(next) = page_data["nextCharOffset"].as_u64()
                    {
                        let total = page_data["textLength"].as_u64().unwrap_or(next);
                        body.push_str(&format!(
                            "\n\n[Truncated at {next} of {total} characters. Call document.read_pages with pages: [{page}] and charOffset: {next} to continue.]"
                        ));
                    }
                    Ok(text("text/plain", body))
                }
                ("text-status" | "ocr-status", []) => Ok(text(
                    "application/json",
                    serde_json::to_string_pretty(&cx.inspect_text(&target)?).unwrap_or_default(),
                )),
                ("page-labels" | "page-numbering", []) => {
                    let mut data = cx.page_labels(&target)?;
                    data["uri"] = uri.into();
                    data["tabId"] = tab.clone().into();
                    data["status"] = "ready".into();
                    Ok(text("application/json", data.to_string()))
                }
                ("annotations" | "notes" | "toc" | "bookmarks" | "opening-page", []) => {
                    let id = match kind.as_str() {
                        "annotations" => "annotation.list",
                        "notes" => "annotation.list_notes",
                        "toc" => "toc.read",
                        "bookmarks" => "bookmarks.read",
                        _ => "document.read_opening_page",
                    };
                    let data =
                        cx.tab_action(cx.target(&target)?, id, json!({"uri": uri}), false)?;
                    Ok(text(
                        "application/json",
                        serde_json::to_string_pretty(&data).unwrap_or_default(),
                    ))
                }
                _ => Err(format!("Unknown EVB document resource kind: {kind}")),
            }
        }
        [host, ..] => Err(format!("Unknown EVB resource host: {host}")),
        [] => Err(format!("Invalid EVB resource URI: {uri}")),
    }
}

fn decode(part: &str) -> Result<String, ()> {
    let bytes = part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = part.get(i + 1..i + 3).ok_or(())?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| ())?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

fn list_resources(cx: &Context) -> Result<Value, String> {
    let view = cx.view(None)?;
    let mut resources = vec![
        json!({"name": "evb_workspace_current", "title": "EVB Viewer current workspace",
        "uri": "evb://workspace/current",
        "description": "Live JSON snapshot of EVB Viewer panes, tabs, active document when present, page numbers, and readiness hints.",
        "mimeType": "application/json"}),
    ];
    for tab in view
        .tabs
        .iter()
        .filter(|t| matches!(t.kind, Kind::Pdf | Kind::Djvu) && t.has_document())
    {
        let safe: String = tab
            .tab_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let encoded: String = url::form_urlencoded::byte_serialize(tab.tab_id.as_bytes()).collect();
        resources.push(json!({"name": format!("evb_document_{safe}_page_text"),
            "title": format!("{} page text", tab.file_name.clone().unwrap_or_else(|| tab.tab_id.clone())),
            "uri": format!("evb://document/{encoded}/page/{}", tab.current_page.unwrap_or(1)),
            "description": "Extracted text of the current page of this open EVB Viewer tab.",
            "mimeType": "text/plain"}));
    }
    Ok(json!({"resources": resources}))
}

fn call_tool(name: &str, params: &Value, cx: &Context) -> Result<Value, String> {
    let window = window_of(params);
    let data = match name {
        "evb_list_capabilities" => {
            let view = cx.view(window)?;
            let target_id = tab_of(params).or_else(|| view.active_tab.clone());
            let target = target_id.as_deref().and_then(|id| view.tab(id));
            let domain = params.get("domain").and_then(Value::as_str);
            let full = params.get("detail") == Some(&json!("full"));
            let capabilities: Vec<Value> = contract()
                .capabilities
                .iter()
                .filter(|t| domain.is_none_or(|d| t["domain"] == d))
                .map(|t| descriptor(t, target, full))
                .collect();
            json!({"activeTabId": view.active_tab, "targetTabId": target.map(|t| t.tab_id.clone()),
                "domain": domain, "detail": if full { "full" } else { "compact" },
                "capabilityCount": capabilities.len(), "capabilities": capabilities})
        }
        "evb_describe_capability" => {
            let requested = params["id"].as_str().map(str::trim).unwrap_or_default();
            let id = alias(requested);
            let template =
                template(id).ok_or_else(|| format!("Unknown EVB capability: {requested}"))?;
            let view = cx.view(window)?;
            let target_id = tab_of(params).or_else(|| view.active_tab.clone());
            let target = target_id.as_deref().and_then(|id| view.tab(id));
            let mut result = json!({"activeTabId": view.active_tab,
                "targetTabId": target.map(|t| t.tab_id.clone()),
                "example": action_example(id, target_id.as_deref(), window),
                "capability": descriptor(template, target, true)});
            if id.starts_with("bookmarks.") {
                result["exampleNote"] = "Example revisions and paths are invented. Use the latest bookmarks.read result.".into();
            }
            if requested != id {
                result["requestedId"] = requested.into();
            }
            result
        }
        "evb_read_resource" => read_resource(params, cx)?,
        "evb_run_action" => run_action(params, cx, false)?,
        "evb_read_action" => run_action(params, cx, true)?,
        "evb_job_status" => json!({"ok": true,
            "jobId": params.get("jobId").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()),
            "status": "not-found", "tracked": false,
            "message": "No tracked EVB MCP job was found. OCR progress is available through evb_run_action with id ocr.status; other EVB MCP actions complete inline or expose progress in the EVB Viewer UI."}),
        "evb_workspace_snapshot" => cx.view(window)?.to_json(),
        "evb_viewer_open_documents" => open_documents(&cx.view(window)?),
        "evb_document_readiness" => readiness(&cx.view(window)?, tab_of(params)),
        "evb_inspect_document_text" => cx.inspect_text(params)?,
        "evb_search_document" | "evb_viewer_search_open_document" => cx.search(params)?,
        "evb_read_document_pages" => cx.read_pages(params)?,
        "evb_activate_tab" => {
            let tab_id = tab_of(params).ok_or("tabId is required.")?;
            cx.run(cx.target(params)?, Command::ActivateTab { tab_id })?
        }
        "evb_go_to_page" => {
            let page = page_param(params)?;
            cx.run(
                cx.target(params)?,
                Command::GoToPage {
                    tab_id: tab_of(params),
                    page,
                },
            )?
        }
        _ => return Err(format!("Unknown tool: {name}")),
    };
    Ok(tool_result(data))
}

fn action_example(id: &str, tab: Option<&str>, window: Option<u64>) -> Value {
    let input = match id {
        "view.activate_tab" => json!({"tabId":tab.unwrap_or("<tabId>")}),
        "annotation.create_note_at_point" => json!({"pageX":0.5,"pageY":0.5}),
        "page_labels.apply_range" => json!({"startPage":1,"style":"D"}),
        "page_labels.set_labels" => json!({"labels":["i"]}),
        "document.set_opening_page" => json!({"page": 1}),
        "page_labels.preview" | "page_labels.apply_plan" => {
            json!({"ranges":[{"startPage":1,"style":"D"}]})
        }
        "bookmarks.preview_tree"
        | "bookmarks.apply_plan"
        | "bookmarks.set_tree"
        | "bookmarks.add_batch" => json!({"revision":1,"bookmarks":[{"title":"Example","page":1}]}),
        "bookmarks.add" => json!({"title":"Example","page":1}),
        "bookmarks.delete_batch" => json!({"revision":1,"paths":[[0]]}),
        "bookmarks.set_style" => json!({"revision":1,"path":[0],"bold":true}),
        "annotation.open_note" | "annotation.focus" | "annotation.delete" => {
            json!({"stableKey":"example"})
        }
        "annotation.update_note" => json!({"stableKey":"example","text":"Example"}),
        "annotation.update_text_markup_color" => json!({"stableKey":"example","color":"#ffd54f"}),
        "annotation.create_text_markup" => json!({"text":"Example"}),
        "annotation.create_shape" => {
            json!({"shape":"rectangle","x":0.1,"y":0.1,"width":0.2,"height":0.2})
        }
        "document.search" => json!({"query": "example"}),
        "view.go_to_page" => json!({"page": 1}),
        "view.set_mode" => json!({"mode": "single"}),
        "ui.open_sidebar_tab" => json!({"tab": "bookmarks"}),
        "annotation.select_tool" => json!({"tool": "highlight"}),
        "bookmarks.update" => json!({"path": [0], "title": "Example"}),
        "bookmarks.delete" => json!({"path": [0], "revision": 1}),
        "page_labels.set_ranges" => json!({"ranges": [{"startPage": 1}]}),
        "page_ops.crop" => {
            json!({"pages": [1], "margins": {"top": 1, "bottom": 0, "left": 0, "right": 0}})
        }
        "page_ops.remove_crop" => json!({"pages": [1]}),
        _ => json!({}),
    };
    let mut example = json!({"id": id, "input": input});
    if let Some(tab) = tab {
        example["tabId"] = tab.into();
    }
    if let Some(window) = window {
        example["windowId"] = window.into();
    }
    example
}

// Only argument refusals need a corrected call. A runtime failure may have
// already changed the document, so never suggest retrying it here.
fn action_hint(name: &str, arguments: &Value, error: String) -> String {
    if !matches!(name, "evb_run_action" | "evb_read_action") {
        return error;
    }
    // An alias left after normalization is ambiguous or malformed. Its target is unknown.
    if INPUT_ALIASES
        .iter()
        .any(|key| arguments.get(*key).is_some())
    {
        return format!("{error} Supply one input object and a valid tabId first.");
    }
    let tab = tab_of(arguments).or_else(|| tab_of(&arguments["input"]));
    let window = window_of(arguments).or_else(|| window_of(&arguments["input"]));
    let id = alias(arguments["id"].as_str().unwrap_or_default().trim());
    let Some(cap) = template(id) else {
        return format!(
            "{error}\nUse evb_list_capabilities to choose an id. Example: {}",
            action_example("workspace.snapshot", tab.as_deref(), window)
        );
    };
    if name == "evb_read_action" && cap["risk"] != "read" {
        return error;
    }
    let note = if id.starts_with("bookmarks.") {
        " Revisions and paths are examples only. Use bookmarks.read first."
    } else {
        ""
    };
    format!(
        "{error}\n{}{note}\nExample: {}",
        advertise::line(cap),
        action_example(id, tab.as_deref(), window)
    )
}

fn merge_alias(input: &mut Map<String, Value>, key: &str, other: &str) -> Result<(), String> {
    if let Some(value) = input.remove(other) {
        if input.get(key).is_some_and(|v| *v != value) {
            return Err(format!("{other} conflicts with {key}."));
        }
        input.insert(key.into(), value);
    }
    Ok(())
}

const INPUT_ALIASES: [&str; 3] = ["params", "args", "arguments"];

fn validate_tool(name: &str, arguments: &Value) -> Result<Value, String> {
    let mut arguments = arguments.clone();
    if arguments.is_null() {
        arguments = json!({});
    }
    if matches!(name, "evb_run_action" | "evb_read_action")
        && let Some(fields) = arguments.as_object_mut()
        && !fields.contains_key("input")
    {
        // Rename only an unambiguous object. Leave every other key for strict validation.
        let mut aliases = INPUT_ALIASES
            .into_iter()
            .filter(|key| fields.contains_key(*key));
        if let Some(key) = aliases.next()
            && aliases.next().is_none()
            && fields[key].is_object()
        {
            let input = fields.remove(key).unwrap();
            fields.insert("input".into(), input);
        }
    }
    // Reject an explicit target before a missing value can default to the active tab.
    let input = &arguments["input"];
    for key in ["tabId", "windowId"] {
        if let (Some(outer), Some(inner)) = (arguments.get(key), input.get(key))
            && outer != inner
        {
            return Err(format!(
                "input.{key} conflicts with {key}. Supply a valid tabId and matching windowId first."
            ));
        }
    }
    for target in [&arguments, input] {
        if (target.get("tabId").is_some() && tab_of(target).is_none())
            || (target.get("windowId").is_some() && window_of(target).is_none())
        {
            return Err(
                "Supply a valid tabId and, if specified, a nonnegative integer windowId first."
                    .into(),
            );
        }
    }
    validate_normalized(name, &mut arguments)
        .map_err(|error| action_hint(name, &arguments, error))?;
    Ok(arguments)
}

fn validate_normalized(name: &str, arguments: &mut Value) -> Result<(), String> {
    let tool = contract()
        .tools
        .iter()
        .find(|t| t["name"] == name)
        .ok_or_else(|| format!("Unknown tool: {name}"))?;
    if name == "evb_go_to_page" {
        normalize_position(arguments, "page")?;
    }
    let label = format!("{name} arguments");
    if matches!(name, "evb_run_action" | "evb_read_action") {
        let Some(fields) = arguments.as_object_mut() else {
            return Err(format!(
                "{label} did not match its advertised schema: / Expected object"
            ));
        };
        let requested = fields.get("id").and_then(Value::as_str).map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| format!("{label} did not match its advertised schema: /id Expected a capability id string"))?;
        let Some(capability) = template(alias(requested)) else {
            return Err(format!(
                "{label} did not match its advertised schema: /id Unknown capability id"
            ));
        };
        let id = capability["id"].as_str().unwrap();
        if let Some(input) = fields.get_mut("input") {
            if matches!(
                id,
                "view.go_to_page"
                    | "annotation.create_text_markup"
                    | "annotation.create_shape"
                    | "annotation.create_note_at_point"
            ) {
                normalize_position(input, "page")?;
                normalize_position(input, "pageNumber")?;
            }
            if id == "annotation.create_text_markup" {
                normalize_position(input, "occurrence")?;
            }
            if let Some(input) = input.as_object_mut() {
                if let (Some(a), Some(b)) = (input.get("page"), input.get("pageNumber"))
                    && a != b
                    && !(a.is_number() && b.is_number() && a.as_f64() == b.as_f64())
                {
                    return Err("pageNumber conflicts with page.".into());
                }
                match id {
                    "annotation.create_text_markup" => {
                        merge_alias(input, "text", "selectionText")?;
                        merge_alias(input, "text", "query")?;
                        merge_alias(input, "markup", "kind")?;
                        merge_alias(input, "markup", "tool")?;
                        merge_alias(input, "matchCase", "caseSensitive")?;
                        merge_alias(input, "withNote", "openNote")?;
                    }
                    "annotation.create_shape" => {
                        merge_alias(input, "shape", "kind")?;
                        merge_alias(input, "shape", "tool")?;
                    }
                    "annotation.update_note" => {
                        merge_alias(input, "text", "note")?;
                        merge_alias(input, "text", "noteText")?;
                    }
                    _ => {}
                }
            }
        }
        let mut canonical = arguments.clone();
        canonical["id"] = id.into();
        if canonical.get("input").is_none() {
            canonical["input"] = json!({});
        }
        let option = tool["inputSchema"]["oneOf"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|o| o["properties"]["id"]["const"] == canonical["id"]);
        match option {
            Some(schema) => schema::validate(&label, &canonical, schema)?,
            None => {
                return Err(format!(
                    "Capability {} is {}; use evb_run_action for non-read capabilities.",
                    canonical["id"].as_str().unwrap_or_default(),
                    capability["risk"].as_str().unwrap_or_default()
                ));
            }
        }
        return Ok(());
    }
    schema::validate(&label, arguments, &tool["inputSchema"])
}

fn tools_for(caller: &Caller) -> Vec<Value> {
    let c = contract();
    c.advertised_tools
        .iter()
        .map(|tool| {
            match (
                caller,
                c.internal_overrides
                    .get(tool["name"].as_str().unwrap_or_default()),
            ) {
                (Caller::Internal(_), Some(over)) => {
                    let mut tool = tool.clone();
                    tool["annotations"] = over["annotations"].clone();
                    tool
                }
                _ => tool.clone(),
            }
        })
        .collect()
}

/// One JSON-RPC message. `None` for a notification.
pub fn process(request: &Value, cx: &Context) -> Option<Value> {
    let Some(object) = request.as_object() else {
        return Some(error_response(
            Value::Null,
            -32600,
            "Invalid JSON-RPC request.",
        ));
    };
    let id = match object.get("id") {
        Some(id @ (Value::String(_) | Value::Number(_) | Value::Null)) => id.clone(),
        _ => Value::Null,
    };
    let notification = !object.contains_key("id");
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if method.is_empty() {
        return Some(error_response(id, -32600, "JSON-RPC method is required."));
    }
    let params = object.get("params").cloned().unwrap_or(Value::Null);
    let params = if params.is_object() {
        params
    } else {
        json!({})
    };
    let c = contract();
    let result = match method {
        "notifications/initialized" => return None,
        "ping" => Ok(json!({})),
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .unwrap_or(&c.protocol_version);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": c.advertised,
                "serverInfo": {"name": cx.identity.name, "title": cx.identity.title, "version": cx.identity.version},
                // Embedded providers already receive the role prompt, including the safety rules.
                "instructions": match cx.caller {
                    Caller::External => c.instructions.as_str(),
                    Caller::Internal(_) => "Read at most 50 pages per call. If truncated, pass every continuation field returned. For navigation, search and read candidate pages before selecting a destination. Read notes and annotations before updating them. For labels and bookmarks, verify against text and images when uncertain. Read DjVu text directly; suggest PDF conversion for DjVu edits/OCR or images.",
                },
                "_meta": {"evb": {"appName": cx.identity.app_name, "isPackaged": cx.identity.is_packaged,
                    "userDataPath": cx.identity.user_data_path,
                    "mcp": {"host": "127.0.0.1", "port": cx.identity.port}}},
            }))
        }
        "tools/list" => Ok(json!({"tools": tools_for(&cx.caller)})),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            if name.is_empty() {
                return Some(error_response(
                    id,
                    -32602,
                    "tools/call requires params.name.",
                ));
            }
            let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
            // An embedded provider is limited to the assistant tools even if
            // its CLI ignored the restriction it was launched with.
            if matches!(cx.caller, Caller::Internal(_))
                && !c.assistant_tools.iter().any(|t| t == name)
            {
                return Some(result_response(
                    id,
                    tool_error(
                        "EVB Assistant may only use EVB Viewer MCP tools.",
                        &arguments,
                    ),
                ));
            }
            let outcome =
                validate_tool(name, &arguments).and_then(|args| call_tool(name, &args, cx));
            Ok(outcome.unwrap_or_else(|error| tool_error(&error, &arguments)))
        }
        "resources/list" => list_resources(cx),
        "resources/templates/list" => Ok(json!({"resourceTemplates": c.resource_templates})),
        "resources/read" => read_resource(&params, cx),
        "prompts/list" => Ok(json!({"prompts": c.prompts})),
        "prompts/get" => {
            let name = params["name"].as_str().map(str::trim).unwrap_or_default();
            match (
                c.prompts.iter().find(|p| p["name"] == name),
                c.prompt_texts.get(name),
            ) {
                (Some(prompt), Some(text)) => {
                    let topic = params["arguments"]["topic"]
                        .as_str()
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .unwrap_or("<topic>");
                    let text = text.as_str().unwrap_or_default().replace("{topic}", topic);
                    Ok(json!({"description": prompt["description"],
                        "messages": [{"role": "user", "content": {"type": "text", "text": text}}]}))
                }
                _ if name.is_empty() => Err("prompts/get requires params.name.".into()),
                _ => Err(format!("Unknown prompt: {name}")),
            }
        }
        _ if notification => return None,
        _ => {
            return Some(error_response(
                id,
                -32601,
                &format!("Method not found: {method}"),
            ));
        }
    };
    if notification {
        return None;
    }
    if matches!(method, "tools/call" | "resources/read" | "resources/list") && cx.caller.ended() {
        return Some(if method == "tools/call" {
            result_response(id, tool_error(NO_TURN, &Value::Null))
        } else {
            error_response(id, -32603, NO_TURN)
        });
    }
    Some(match result {
        Ok(result) => result_response(id, result),
        Err(message) => error_response(id, -32603, &message),
    })
}

/// A batch or a single message, as the HTTP handler receives it.
pub fn process_body(body: &[u8], cx: &Context) -> (u16, Option<Value>) {
    let Ok(parsed) = serde_json::from_slice::<Value>(body) else {
        return (
            400,
            Some(error_response(
                Value::Null,
                -32700,
                "Invalid JSON-RPC request body.",
            )),
        );
    };
    match parsed {
        Value::Array(items) => {
            if items.len() > 32 {
                return (
                    400,
                    Some(error_response(
                        Value::Null,
                        -32600,
                        "JSON-RPC batch is too large.",
                    )),
                );
            }
            let mut responses: Vec<Value> =
                items.iter().filter_map(|item| process(item, cx)).collect();
            // A later call can outlive the admission of earlier reads in the same batch.
            if cx.caller.ended() {
                for response in &mut responses {
                    *response = error_response(response["id"].take(), -32603, NO_TURN);
                }
            }
            if responses.is_empty() {
                (202, None)
            } else {
                (200, Some(Value::Array(responses)))
            }
        }
        single => match process(&single, cx) {
            Some(response) => (200, Some(response)),
            None => (202, None),
        },
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod action_tests {
    use super::*;

    #[test]
    fn action_input_aliases_preserve_and_validate_the_payload() {
        for key in ["params", "args", "arguments"] {
            for name in ["evb_read_action", "evb_run_action"] {
                let args = json!({"id":"document.search", (key): {"query":"example"}});
                assert_eq!(
                    validate_tool(name, &args).unwrap(),
                    json!({"id":"document.search", "input":{"query":"example"}})
                );
                let bad = json!({"id":"document.search", (key): {"query": 42}});
                let error = validate_tool(name, &bad).unwrap_err();
                assert!(
                    error.contains("/input/query") && error.contains("Expected string"),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn ambiguous_or_extra_fields_are_reported() {
        for args in [
            json!({"params":{}, "args":{}}),
            json!({"input":{}, "arguments":{}}),
            json!({"params":false}),
            json!({"args":{}, "foo":1}),
        ] {
            let mut call = args;
            call["id"] = "document.read_pages".into();
            let error = validate_tool("evb_read_action", &call).unwrap_err();
            assert!(
                error.contains("Unknown field")
                    && error.contains("Allowed:")
                    && error.contains("input"),
                "{error}"
            );
        }
    }

    #[test]
    fn advertised_action_examples_match_their_schemas() {
        let cx = Context {
            identity: &tests::identity(),
            caller: Caller::External,
            workspace: &crate::assistant::workspace::double::Fake::new(vec![]),
            cancel: &Cancel::default(),
        };
        for tool in &tools_for(&Caller::External) {
            let name = tool["name"].as_str().unwrap();
            if matches!(name, "evb_read_action" | "evb_run_action") {
                let first = tool["description"]
                    .as_str()
                    .unwrap()
                    .split('.')
                    .next()
                    .unwrap();
                assert!(first.contains("\"id\"") && first.contains("\"input\""));
                let strict = contract().tools.iter().find(|t| t["name"] == name).unwrap();
                for option in strict["inputSchema"]["oneOf"].as_array().unwrap() {
                    let id = option["properties"]["id"]["const"].as_str().unwrap();
                    let result = tests::tool(&cx, "evb_describe_capability", json!({"id":id}));
                    let example = &result["structuredContent"]["example"];
                    assert_eq!(example["id"], id);
                    assert!(example["input"].is_object());
                    schema::validate(id, example, option).unwrap();
                }
            }
        }
    }
}
