use super::*;
use crate::assistant::workspace::Guard;
use crate::assistant::{
    scope::{Binding, Scopes},
    workspace::double::{Fake, tab},
};

fn identity() -> Identity {
    Identity {
        name: "evb_viewer".into(),
        title: "EVB Viewer".into(),
        app_name: "EVB Viewer".into(),
        version: "0.1.0".into(),
        is_packaged: true,
        user_data_path: None,
        port: 38671,
    }
}

fn call(cx: &Context, method: &str, params: Value) -> Value {
    process(
        &json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}),
        cx,
    )
    .unwrap()
}

fn tool(cx: &Context, name: &str, arguments: Value) -> Value {
    call(
        cx,
        "tools/call",
        json!({"name": name, "arguments": arguments}),
    )["result"]
        .clone()
}

#[test]
fn the_contract_matches_the_typescript_server_exactly() {
    let golden: Value = serde_json::from_str(include_str!("contract.json")).unwrap();
    let fake = Fake::new(vec![]);
    let cancel = Cancel::default();
    let id = identity();
    let external = Context {
        identity: &id,
        caller: Caller::External,
        workspace: &fake,
        cancel: &cancel,
    };
    assert_eq!(
        call(&external, "tools/list", json!({}))["result"]["tools"],
        golden["tools"]
    );
    let scopes = Scopes::default();
    let internal = Context {
        identity: &id,
        caller: Caller::Internal {
            scopes,
            session: "s".into(),
        },
        workspace: &fake,
        cancel: &cancel,
    };
    let tools = call(&internal, "tools/list", json!({}))["result"]["tools"].clone();
    let run = tools
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "evb_run_action")
        .unwrap();
    assert_eq!(
        run["annotations"],
        golden["internalOverrides"]["evb_run_action"]["annotations"]
    );
    let init = call(
        &external,
        "initialize",
        json!({"protocolVersion": "2025-06-18"}),
    )["result"]
        .clone();
    assert_eq!(init["protocolVersion"], "2025-06-18");
    assert_eq!(init["instructions"], golden["instructions"]);
    assert_eq!(init["capabilities"], golden["capabilitiesAdvertised"]);
    assert_eq!(init["serverInfo"]["name"], "evb_viewer");
    assert_eq!(
        call(&external, "initialize", json!({}))["result"]["protocolVersion"],
        golden["protocolVersion"]
    );
    assert_eq!(
        call(&external, "prompts/list", json!({}))["result"]["prompts"],
        golden["prompts"]
    );
    assert_eq!(
        call(&external, "resources/templates/list", json!({}))["result"]["resourceTemplates"],
        golden["resourceTemplates"]
    );
    let prompt = call(
        &external,
        "prompts/get",
        json!({"name": "evb_find_in_current_pdf", "arguments": {"topic": "Ablaut"}}),
    );
    assert!(
        prompt["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .starts_with("Find \"Ablaut\"")
    );
    let mut health = golden["health"].clone();
    for key in ["name", "title", "appName", "version"] {
        health[key] = id.health()[key].clone();
    }
    health["port"] = 38671.into();
    assert_eq!(id.health(), health);
    // Every advertised capability is listed, with the same compact fields.
    let listed = tool(&external, "evb_list_capabilities", json!({}));
    let ids: Vec<_> = listed["structuredContent"]["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].clone())
        .collect();
    let golden_ids: Vec<_> = golden["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].clone())
        .collect();
    assert_eq!(ids, golden_ids);
    let full = tool(
        &external,
        "evb_list_capabilities",
        json!({"detail": "full"}),
    );
    for (native, golden) in full["structuredContent"]["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .zip(golden["capabilities"].as_array().unwrap())
    {
        for key in [
            "id",
            "domain",
            "title",
            "summary",
            "risk",
            "inputSchema",
            "policy",
        ] {
            assert_eq!(native[key], golden[key], "{key} of {}", golden["id"]);
        }
    }
    for (alias, canonical) in golden["aliasProbe"].as_object().unwrap() {
        assert_eq!(super::alias(alias), canonical);
    }
}

#[test]
fn malformed_requests_get_the_typescript_errors() {
    let fake = Fake::new(vec![]);
    let cancel = Cancel::default();
    let id = identity();
    let cx = Context {
        identity: &id,
        caller: Caller::External,
        workspace: &fake,
        cancel: &cancel,
    };
    assert_eq!(process(&json!([1]), &cx).unwrap()["error"]["code"], -32600);
    assert_eq!(
        process(&json!({"id": 1}), &cx).unwrap()["error"]["code"],
        -32600
    );
    assert!(process(&json!({"method": "notifications/initialized"}), &cx).is_none());
    assert!(process(&json!({"method": "unknown/notification"}), &cx).is_none());
    assert_eq!(call(&cx, "nope", json!({}))["error"]["code"], -32601);
    assert_eq!(process_body(b"{", &cx).0, 400);
    let batch: Vec<Value> = (0..33)
        .map(|i| json!({"jsonrpc": "2.0", "id": i, "method": "ping"}))
        .collect();
    assert_eq!(
        process_body(&serde_json::to_vec(&batch).unwrap(), &cx).0,
        400
    );
    let refused = tool(
        &cx,
        "evb_go_to_page",
        json!({"page": 2, "path": "/etc/passwd"}),
    );
    assert_eq!(refused["isError"], true);
    assert!(
        refused["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("did not match its advertised schema")
    );
    let unknown = tool(&cx, "evb_run_action", json!({"id": "shell.exec"}));
    assert!(
        unknown["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("/id Unknown capability id")
    );
    let write = tool(&cx, "evb_read_action", json!({"id": "file.save"}));
    assert!(
        write["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("use evb_run_action")
    );
    let later = tool(&cx, "evb_run_action", json!({"id": "ocr.start"}));
    assert!(
        later["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("not available in this EVB Viewer build")
    );
}

#[test]
fn external_callers_see_the_window_and_navigate_by_page() {
    let fake = Fake::new(vec![
        tab("tab-a", "a.pdf", "r1"),
        tab("tab-b", "b.pdf", "r1"),
    ]);
    let cancel = Cancel::default();
    let id = identity();
    let cx = Context {
        identity: &id,
        caller: Caller::External,
        workspace: &fake,
        cancel: &cancel,
    };
    let docs = tool(&cx, "evb_viewer_open_documents", json!({}))["structuredContent"].clone();
    assert_eq!(docs["documentCount"], 2);
    assert_eq!(docs["activeDocument"]["fileName"], "a.pdf");
    let moved = tool(&cx, "evb_go_to_page", json!({"tabId": "tab-b", "page": 3}));
    assert_eq!(moved["structuredContent"]["page"], 3);
    assert_eq!(
        fake.view.lock().unwrap().tab("tab-b").unwrap().current_page,
        Some(3)
    );
    let dry = tool(
        &cx,
        "evb_run_action",
        json!({"id": "view.go_to_page", "input": {"page": 2}, "dryRun": true}),
    );
    assert_eq!(dry["structuredContent"]["wouldRun"], true);
    assert_eq!(fake.applied.lock().unwrap().len(), 1);
    let text = tool(
        &cx,
        "evb_read_document_pages",
        json!({"tabId": "tab-a", "pages": [2, 1]}),
    );
    assert_eq!(text["structuredContent"]["pages"][0]["page"], 1);
    assert_eq!(text["structuredContent"]["truncated"], false);
    let found = tool(
        &cx,
        "evb_search_document",
        json!({"tabId": "tab-a", "query": "PAGE 3", "pages": [3, 4]}),
    );
    assert_eq!(found["structuredContent"]["totalMatches"], 1);
    assert_eq!(found["structuredContent"]["results"][0]["page"], 3);
    let resource = call(
        &cx,
        "resources/read",
        json!({"uri": "evb://document/tab-a/page/2"}),
    );
    assert_eq!(
        resource["result"]["contents"][0]["text"],
        "tab-a page 2 at r1"
    );
}

fn bound(scopes: &Scopes, guard: Guard) -> Binding {
    let binding = Binding {
        session: "chat-a".into(),
        turn: scopes.next_turn(),
        window: 1,
        guard,
    };
    scopes.bind(binding.clone());
    binding
}

#[test]
fn an_embedded_turn_sees_and_touches_only_its_own_document() {
    let fake = Fake::new(vec![
        tab("tab-a", "a.pdf", "r1"),
        tab("tab-b", "b.pdf", "r1"),
    ]);
    let cancel = Cancel::default();
    let id = identity();
    let scopes = Scopes::default();
    let guard = fake.view.lock().unwrap().tab("tab-a").unwrap().guard();
    let binding = bound(&scopes, guard);
    let cx = Context {
        identity: &id,
        caller: Caller::Internal {
            scopes: scopes.clone(),
            session: "chat-a".into(),
        },
        workspace: &fake,
        cancel: &cancel,
    };
    // The user brings tab B to the front; the turn still sees only A.
    fake.view.lock().unwrap().active_tab = Some("tab-b".into());
    let snapshot = tool(&cx, "evb_workspace_snapshot", json!({}))["structuredContent"].clone();
    assert_eq!(snapshot["activeTabId"], "tab-a");
    assert_eq!(snapshot["tabs"].as_array().unwrap().len(), 1);
    let denied = |result: Value, text: &str| {
        assert_eq!(result["isError"], true, "{result}");
        assert!(
            result["structuredContent"]["message"]
                .as_str()
                .unwrap()
                .contains(text),
            "{result}"
        );
    };
    // This turn began in A. Its resource and both capability spellings must
    // still read A while B is in front.
    for kind in ["page-labels", "page-numbering"] {
        let uri = format!("evb://document/tab-a/{kind}");
        let result = tool(&cx, "evb_read_resource", json!({"uri": uri}));
        let contents = &result["structuredContent"]["contents"][0];
        assert_eq!(contents["uri"], uri, "{result}");
        let data: Value = serde_json::from_str(contents["text"].as_str().unwrap()).unwrap();
        assert_eq!(data["tabId"], "tab-a");
        assert_eq!(data["status"], "ready");
        assert_eq!(data["labels"], json!(["1", "2", "3", "4"]));
        denied(
            tool(
                &cx,
                "evb_read_resource",
                json!({"uri": format!("evb://document/tab-b/{kind}")}),
            ),
            "different tab",
        );
    }
    for id in ["page_labels.read", "page_numbering.read"] {
        let result = tool(&cx, "evb_read_action", json!({"id": id}));
        assert_eq!(result["structuredContent"]["isDefault"], true, "{result}");
        assert_eq!(result["structuredContent"]["summary"]["lastLabel"], "4");
    }
    denied(
        tool(
            &cx,
            "evb_run_action",
            json!({"id": "view.go_to_page", "tabId": "tab-b", "input": {"page": 2}}),
        ),
        "different tab",
    );
    denied(
        tool(&cx, "evb_workspace_snapshot", json!({"windowId": 2})),
        "different window",
    );
    // Another conversation's token has no turn.
    let other = Context {
        caller: Caller::Internal {
            scopes: scopes.clone(),
            session: "chat-b".into(),
        },
        ..cx
    };
    denied(
        tool(&other, "evb_workspace_snapshot", json!({})),
        "No active assistant turn",
    );
    // The user replaces the document in the bound tab.
    {
        let mut view = fake.view.lock().unwrap();
        let a = view.tabs.iter_mut().find(|t| t.tab_id == "tab-a").unwrap();
        a.instance = Some(99);
        a.file_name = Some("other.pdf".into());
    }
    let cx = Context {
        caller: Caller::Internal {
            scopes: scopes.clone(),
            session: "chat-a".into(),
        },
        ..other
    };
    denied(
        tool(&cx, "evb_read_action", json!({"id": "document.read_pages"})),
        "document changed",
    );
    denied(
        tool(
            &cx,
            "evb_read_resource",
            json!({"uri":"evb://document/tab-a/page-labels"}),
        ),
        "document changed",
    );
    denied(
        tool(
            &cx,
            "evb_run_action",
            json!({"id": "view.go_to_page", "input": {"page": 2}}),
        ),
        "document changed",
    );
    assert!(fake.applied.lock().unwrap().is_empty());
    scopes.unbind("chat-a", binding.turn);
    denied(
        tool(&cx, "evb_workspace_snapshot", json!({})),
        "No active assistant turn",
    );
}

#[test]
fn a_late_effect_after_the_user_switches_documents_is_denied() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let cancel = Cancel::default();
    let id = identity();
    let scopes = Scopes::default();
    let guard = fake.view.lock().unwrap().tab("tab-a").unwrap().guard();
    bound(&scopes, guard);
    let cx = Context {
        identity: &id,
        caller: Caller::Internal {
            scopes: scopes.clone(),
            session: "chat-a".into(),
        },
        workspace: &fake,
        cancel: &cancel,
    };
    // Planned against a.pdf; the user opens another book in the tab before it lands.
    *fake.interleave.lock().unwrap() = Some(Box::new(|view| {
        let a = view.tabs.iter_mut().find(|t| t.tab_id == "tab-a").unwrap();
        a.instance = Some(42);
        a.revision = Some("other".into());
    }));
    let result = tool(&cx, "evb_run_action", json!({"id": "file.save"}));
    assert!(
        result["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("document changed")
    );
    assert!(fake.applied.lock().unwrap().is_empty());
    // An external caller's effect is guarded by the snapshot it planned against.
    let external = Context {
        caller: Caller::External,
        ..cx
    };
    *fake.interleave.lock().unwrap() = Some(Box::new(|view| {
        view.tabs[0].revision = Some("edited".into());
    }));
    let result = tool(&external, "evb_go_to_page", json!({"page": 3}));
    assert!(
        result["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("document changed")
    );
    assert!(fake.applied.lock().unwrap().is_empty());
}

#[test]
fn the_turn_follows_its_own_save_and_rejects_an_unrelated_change() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let cancel = Cancel::default();
    let id = identity();
    let scopes = Scopes::default();
    let guard = fake.view.lock().unwrap().tab("tab-a").unwrap().guard();
    bound(&scopes, guard);
    let cx = Context {
        identity: &id,
        caller: Caller::Internal {
            scopes: scopes.clone(),
            session: "chat-a".into(),
        },
        workspace: &fake,
        cancel: &cancel,
    };
    let saved = tool(&cx, "evb_run_action", json!({"id": "file.save"}));
    assert_eq!(saved["structuredContent"]["saved"], true, "{saved}");
    assert_eq!(
        scopes.current("chat-a").unwrap().guard.revision.as_deref(),
        Some("r1+saved")
    );
    // Read again after the save: the turn reads the successor revision.
    let read = tool(
        &cx,
        "evb_read_action",
        json!({"id": "document.read_pages", "input": {"pages": [1]}}),
    );
    assert_eq!(
        read["structuredContent"]["pages"][0]["text"],
        "tab-a page 1 at r1+saved"
    );
    // A change the turn did not make is not followed.
    fake.view.lock().unwrap().tabs[0].revision = Some("user-edit".into());
    let read = tool(
        &cx,
        "evb_read_action",
        json!({"id": "document.read_pages", "input": {"pages": [1]}}),
    );
    assert!(
        read["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("document changed")
    );
}

#[test]
fn a_cancelled_request_applies_nothing() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let cancel = Cancel::default();
    cancel.cancel();
    let id = identity();
    let cx = Context {
        identity: &id,
        caller: Caller::External,
        workspace: &fake,
        cancel: &cancel,
    };
    let result = tool(&cx, "evb_go_to_page", json!({"page": 3}));
    assert_eq!(result["isError"], true);
    assert!(fake.applied.lock().unwrap().is_empty());
}

#[test]
fn an_embedded_turn_is_denied_the_tools_its_cli_was_told_to_drop() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let cancel = Cancel::default();
    let id = identity();
    let scopes = Scopes::default();
    let guard = fake.view.lock().unwrap().tab("tab-a").unwrap().guard();
    bound(&scopes, guard);
    let cx = Context {
        identity: &id,
        caller: Caller::Internal {
            scopes,
            session: "chat-a".into(),
        },
        workspace: &fake,
        cancel: &cancel,
    };
    // Every server tool that is not an assistant tool, as --disallowedTools names them.
    for name in crate::assistant::providers::claude::disallowed_tools() {
        let tool_name = name.trim_start_matches("mcp__evb__");
        let result = tool(&cx, tool_name, json!({"page": 2}));
        assert_eq!(result["isError"], true, "{tool_name}");
        assert!(
            result["structuredContent"]["message"]
                .as_str()
                .unwrap()
                .contains("may only use EVB Viewer MCP tools")
        );
    }
    assert!(fake.applied.lock().unwrap().is_empty());
    // The assistant's own tools still work, and an external client keeps all of them.
    assert_ne!(
        tool(&cx, "evb_workspace_snapshot", json!({}))["isError"],
        true
    );
    let external = Context {
        caller: Caller::External,
        ..cx
    };
    assert_eq!(
        tool(&external, "evb_go_to_page", json!({"page": 2}))["structuredContent"]["page"],
        2
    );
}
