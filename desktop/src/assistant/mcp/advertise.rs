//! Compact discovery only. Dispatch always validates against the original branches.
use serde_json::{Value, json};

fn shape(schema: &Value) -> String {
    if let Some(parts) = schema["allOf"].as_array() {
        return parts.iter().map(shape).collect();
    }
    if let Some(options) = schema["anyOf"].as_array() {
        if options.iter().all(|s| s["required"].is_array()) {
            return format!(
                " +({})",
                options
                    .iter()
                    .filter_map(|s| s["required"][0].as_str())
                    .collect::<Vec<_>>()
                    .join("|")
            );
        }
        return options.iter().map(shape).collect::<Vec<_>>().join("|");
    }
    if let Some(values) = schema["enum"].as_array() {
        let short = values
            .iter()
            .filter(|v| values.len() <= 8 || v.as_str().is_some_and(|s| s.len() == 1))
            .map(Value::to_string)
            .collect::<Vec<_>>();
        if !short.is_empty() {
            return short.join("|");
        }
    }
    if let Some(fields) = schema["properties"].as_object() {
        let required = schema["required"].as_array();
        if fields.contains_key("pageYRatio")
            && fields.contains_key("title")
            && !fields.contains_key("bookmark")
            && required.is_none_or(Vec::is_empty)
        {
            return "Bookmark".into();
        }
        let mut args = Vec::new();
        for (key, value) in fields {
            let needed = required.is_some_and(|r| r.iter().any(|k| k == key));
            if !needed
                && (matches!(
                    key.as_str(),
                    "tabId" | "revision" | "pageNumber" | "pageIndex" | "entries" | "bookmark"
                ) || value["description"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("Alias for")))
            {
                continue;
            }
            let mark = if needed { "" } else { "?" };
            args.push(format!("{key}{mark}:{}", shape(value)));
        }
        return format!("{{{}}}", args.join(","));
    }
    match schema["type"].as_str() {
        Some("array") => format!("[{}]", shape(&schema["items"])),
        Some("integer") => "int".into(),
        Some("number") => "num".into(),
        Some("boolean") => "bool".into(),
        Some(kind) => kind.into(),
        None => "any".into(),
    }
}

pub(super) fn line(cap: &Value) -> String {
    let id = cap["id"].as_str().unwrap();
    let title = cap["title"].as_str().unwrap();
    let args = shape(&cap["inputSchema"]);
    let meaning = match id {
        "page_labels.preview" | "page_labels.apply_plan" => {
            "ranges replace ALL numbering; segments change only named inclusive spans by default"
        }
        "page_labels.set_ranges" => "Replace ALL page-label ranges",
        "bookmarks.set_style" => "Path and range selectors require revision from bookmarks.read",
        "bookmarks.apply_plan" | "bookmarks.set_tree" => "Replace ALL bookmarks",
        "bookmarks.add" | "bookmarks.add_batch" | "bookmarks.update" => "Keep other bookmarks",
        "annotation.create_text_markup" => {
            "occurrence starts at 1 on this page. Reuse the literal search query, matchCase and wholeWord"
        }
        "document.read_pages" => "Max 50; continue with every returned continuation field",
        "history.undo" => "Undo, revert or take back",
        _ => title,
    };
    format!("{id} {args} {meaning}")
}

pub(super) fn tools(strict: &[Value], caps: &[Value]) -> Vec<Value> {
    strict
        .iter()
        .filter(|tool| tool["name"] != "evb_viewer_search_open_document")
        .map(|tool| advertise(tool, caps))
        .collect()
}

fn advertise(strict: &Value, caps: &[Value]) -> Value {
    let mut tool = strict.clone();
    let name = strict["name"].as_str().unwrap();
    if !matches!(name, "evb_run_action" | "evb_read_action") {
        if name == "evb_read_document_pages" {
            tool["description"] =
                "Read up to 50 PDF pages. Continue with every returned continuation field.".into();
            return tool;
        }
        let text = strict["description"].as_str().unwrap();
        tool["description"] = text
            .split_once(". ")
            .map_or(text, |(first, _)| &text[..=first.len()])
            .into();
        return tool;
    }
    let mut ids = Vec::new();
    let purpose = if name == "evb_read_action" {
        "Read or preview"
    } else {
        "Run an action"
    };
    let mut description = format!(
        r#"{purpose} with {{"id":"action","input":{{}}}}. Put action fields inside input. Optional windowId, tabId, dryRun outside input. ? optional, + requires one. Bookmark={{title,page,pageYRatio?,items?:[Bookmark]}}. Use revision and paths from the latest bookmarks.read. Details: evb_describe_capability."#
    );
    for branch in strict["inputSchema"]["oneOf"].as_array().unwrap() {
        let props = &branch["properties"];
        let id = props["id"]["const"].as_str().unwrap();
        let cap = caps.iter().find(|c| c["id"] == id).unwrap();
        description.push('\n');
        description.push_str(&line(cap));
        ids.push(id);
    }
    tool["description"] = description.into();
    tool["inputSchema"] = json!({
        "type": "object",
        "required": ["id", "input"],
        "additionalProperties": false,
        "properties": {
            "id": {"type": "string", "enum": ids},
            "input": {"type": "object"},
            "tabId": {"type": "string"},
            "windowId": {"type": "number"},
            "dryRun": {"type": "boolean"}
        }
    });
    tool
}
