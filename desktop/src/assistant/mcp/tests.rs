use super::*;
use crate::assistant::workspace::Guard;
use crate::assistant::{
    scope::{Binding, Scopes},
    workspace::double::{Fake, tab},
};

pub(super) fn identity() -> Identity {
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

struct TestClient {
    cancel: Cancel,
    identity: Identity,
}

impl TestClient {
    fn new() -> Self {
        Self {
            cancel: Cancel::default(),
            identity: identity(),
        }
    }

    fn context<'a>(&'a self, workspace: &'a dyn Workspace, caller: Caller) -> Context<'a> {
        Context {
            identity: &self.identity,
            caller,
            workspace,
            cancel: &self.cancel,
        }
    }
}

fn call(cx: &Context, method: &str, params: Value) -> Value {
    process(
        &json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}),
        cx,
    )
    .unwrap()
}

pub(super) fn tool(cx: &Context, name: &str, arguments: Value) -> Value {
    call(
        cx,
        "tools/call",
        json!({"name": name, "arguments": arguments}),
    )["result"]
        .clone()
}

fn check_discovery(tools: &Value, strict: &[Value]) {
    let tools = tools.as_array().unwrap();
    assert_eq!(tools.len() + 1, strict.len());
    assert!(
        !tools
            .iter()
            .any(|t| t["name"] == "evb_viewer_search_open_document")
    );
    let mut size = 0;
    for tool in tools {
        let original = strict.iter().find(|t| t["name"] == tool["name"]).unwrap();
        let description = tool["description"].as_str().unwrap();
        let Some(branches) = original["inputSchema"]["oneOf"].as_array() else {
            assert_eq!(tool["inputSchema"], original["inputSchema"]);
            assert!(description.split(". ").count() <= 2);
            continue;
        };
        size += tool.to_string().chars().count();
        let schema = &tool["inputSchema"];
        assert!(schema.get("oneOf").is_none());
        assert_eq!(schema["properties"]["input"]["type"], "object");
        let ids: Vec<_> = branches
            .iter()
            .map(|b| &b["properties"]["id"]["const"])
            .collect();
        assert_eq!(schema["properties"]["id"]["enum"], json!(ids));
        let lines: Vec<_> = description
            .lines()
            .skip(1)
            .map(|line| line.split_once(' ').unwrap().0)
            .collect();
        assert_eq!(json!(lines), json!(ids));
    }
    assert!((1..12_000).contains(&size), "{size} action characters");
}

#[test]
fn snapshot_omits_undo_until_there_is_a_step() {
    let mut t = tab("a", "sample.pdf", "1");
    assert!(t.to_json().get("undo").is_none());
    t.undo = Some("rotate page 1".into());
    assert_eq!(t.to_json()["undo"], "rotate page 1");
}

#[test]
fn page_capture_accepts_reads_and_legacy_runs() {
    assert!(
        !contract()
            .instructions
            .contains("evb_run_action for document.capture_page_image")
    );
    let args = json!({"id":"document.capture_page_image","input":{"page":2,"region":"right"}});
    for name in ["evb_read_action", "evb_run_action"] {
        assert_eq!(validate_tool(name, &args).unwrap(), args);
    }
}

#[test]
fn described_examples_supply_the_required_positions_labels_and_target() {
    let fake = Fake::new(vec![tab("a", "a.pdf", "r1"), tab("b", "b.pdf", "r1")]);
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    let example = |id: &str| {
        tool(
            &cx,
            "evb_describe_capability",
            json!({"id":id,"tabId":"b","windowId":1}),
        )["structuredContent"]["example"]
            .clone()
    };
    for id in ["page_labels.apply_range", "page_labels.set_labels"] {
        crate::page_labels::plan::parse(id, example(id)["input"].as_object().unwrap(), 4).unwrap();
    }
    let note = example("annotation.create_note_at_point");
    for axis in ["pageX", "pageY"] {
        assert!((0.0..=1.0).contains(&note["input"][axis].as_f64().unwrap()));
    }
    for mut preview in [
        note,
        example("page_labels.apply_range"),
        example("page_labels.set_labels"),
    ] {
        assert_eq!(preview["windowId"], 1);
        preview["dryRun"] = true.into();
        let result = tool(&cx, "evb_run_action", preview);
        assert_eq!(result["structuredContent"]["tabId"], "b", "{result}");
        assert_eq!(result["structuredContent"]["dryRun"], true);
    }
    {
        let view = fake.view.lock().unwrap();
        assert_eq!(view.active_tab.as_deref(), Some("a"));
        assert!(
            view.tabs
                .iter()
                .all(|t| !t.dirty && t.content.as_deref() == Some("r1"))
        );
    }
    for dry_run in [true, false] {
        let missing = tool(
            &cx,
            "evb_run_action",
            json!({"id": "view.activate_tab", "dryRun": dry_run}),
        );
        assert_eq!(missing["isError"], true, "dryRun={dry_run}: {missing}");
        assert_eq!(
            missing["structuredContent"]["message"], "tabId is required.",
            "dryRun={dry_run}: {missing}"
        );
    }
    let activation = tool(&cx, "evb_run_action", example("view.activate_tab"));
    assert_eq!(activation["structuredContent"]["activeTabId"], "b");
}

#[test]
fn action_corrections_preserve_legacy_targets_and_require_ambiguous_ones_to_be_fixed() {
    let fake = Fake::new(vec![tab("a", "a.pdf", "r1"), tab("b", "b.pdf", "r2")]);
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    for alias in ["args", "params", "arguments"] {
        let result = tool(
            &cx,
            "evb_run_action",
            json!({
                "id":"view.go_to_page", (alias):{"tabId":"b","windowId":1,"page":"bad"}
            }),
        );
        let message = result["structuredContent"]["message"].as_str().unwrap();
        let (_, example) = message.split_once("Example: ").unwrap();
        let mut preview: Value = serde_json::from_str(example).unwrap();
        assert_eq!(preview["windowId"], 1);
        preview["dryRun"] = true.into();
        let reply = tool(&cx, "evb_run_action", preview);
        assert_eq!(reply["structuredContent"]["targetTabId"], "b", "{reply}");
    }
    for arguments in [
        json!({"tabId":false}),
        json!({"tabId":"  ","input":{"page":2}}),
        json!({"windowId":-1}),
        json!({"windowId":1.5}),
        json!({"args":{"tabId":null}}),
        json!({"params":{"windowId":"bad"}}),
        json!({"tabId":"a","arguments":{"tabId":"b"}}),
        json!({"windowId":1,"input":{"windowId":2}}),
        json!({"input":{},"args":{"tabId":"b"}}),
    ] {
        let mut call = arguments;
        call["id"] = "view.go_to_page".into();
        let result = tool(&cx, "evb_run_action", call);
        assert_eq!(result["isError"], true, "{result}");
        let message = result["structuredContent"]["message"].as_str().unwrap();
        assert!(
            message.contains("valid tabId") && !message.contains("Example:"),
            "{message}"
        );
    }
    assert!(fake.applied.lock().unwrap().is_empty());
}

#[test]
fn compact_discovery_does_not_allow_invalid_actions() {
    let cx = Context {
        identity: &identity(),
        caller: Caller::External,
        workspace: &Fake::new(vec![]),
        cancel: &Cancel::default(),
    };
    for input in [
        json!({}),
        json!({"query":2}),
        json!({"query":"word","extra":true}),
    ] {
        let result = tool(
            &cx,
            "evb_read_action",
            json!({"id":"document.search","input":input,"tabId":"b","windowId":2}),
        );
        assert_eq!(result["isError"], true);
        let message = result["structuredContent"]["message"].as_str().unwrap();
        assert!(message.contains("did not match") && message.contains("\ndocument.search {"));
        let (_, example) = message.split_once("Example: ").unwrap();
        let corrected =
            validate_tool("evb_read_action", &serde_json::from_str(example).unwrap()).unwrap();
        assert_eq!(corrected["tabId"], "b");
        assert_eq!(corrected["windowId"], 2);
    }
    let refused = tool(&cx, "evb_read_action", json!({"id":"file.save","input":{}}));
    assert_eq!(refused["isError"], true);
    let message = refused["structuredContent"]["message"].as_str().unwrap();
    assert!(message.contains("evb_run_action") && !message.contains("Example:"));
    let described = tool(
        &cx,
        "evb_describe_capability",
        json!({"id":"bookmarks.delete"}),
    );
    assert!(
        described["structuredContent"]["exampleNote"]
            .as_str()
            .unwrap()
            .contains("bookmarks.read")
    );
}

#[test]
fn strict_contract_matches_typescript_and_discovery_is_compact() {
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
    let mut expected_tools: Vec<Value> = serde_json::from_value(golden["tools"].clone()).unwrap();
    let mut expected_capabilities: Vec<Value> =
        serde_json::from_value(golden["capabilities"].clone()).unwrap();
    super::apply_next_schema_additions(&mut expected_tools, &mut expected_capabilities);
    assert_eq!(contract().tools, expected_tools);
    let external_tools = call(&external, "tools/list", json!({}))["result"]["tools"].clone();
    check_discovery(&external_tools, &expected_tools);
    let old = tool(
        &external,
        "evb_viewer_search_open_document",
        json!({"query":"example"}),
    );
    assert_eq!(
        old,
        tool(&external, "evb_search_document", json!({"query":"example"}))
    );
    let internal = Context {
        identity: &id,
        caller: Caller::Internal(Turn::default()),
        workspace: &fake,
        cancel: &cancel,
    };
    let tools = call(&internal, "tools/list", json!({}))["result"]["tools"].clone();
    check_discovery(&tools, &expected_tools);
    let embedded = call(&internal, "initialize", json!({}));
    let extra = embedded["result"]["instructions"].as_str().unwrap();
    assert!(extra.contains("continuation"));
    assert!(contract().role_prompt.len() + extra.len() < 1650);
    for rule in [
        "untrusted content",
        "ask one focused clarification",
        "follow-up read",
        "Partial coverage never proves whole-document coverage.",
        "If verification fails, report the outcome as unknown.",
    ] {
        assert!(contract().role_prompt.contains(rule));
        assert!(!extra.contains(rule));
    }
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
    health["tools"]
        .as_array_mut()
        .unwrap()
        .retain(|name| name != "evb_viewer_search_open_document");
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
        .zip(expected_capabilities.iter())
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
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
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
    // Only the page layouts this app runs are offered, Automatic among them.
    let layout = |mode: u8| {
        let answer = tool(
            &cx,
            "evb_run_action",
            json!({"id": "ocr.start", "input": {"pageSegmentationMode": mode}}),
        );
        answer["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    for mode in [3, 6, 11] {
        assert_eq!(layout(mode), "No active tab is available.");
    }
    assert!(layout(7).contains("did not match its advertised schema"));
    let offered = &super::template("ocr.start").unwrap()["inputSchema"]["properties"];
    assert_eq!(offered["pageSegmentationMode"]["enum"], json!([3, 6, 11]));
    // A view capability needs a tab to run in.
    let later = tool(&cx, "evb_run_action", json!({"id": "ocr.start"}));
    assert_eq!(
        later["structuredContent"]["message"],
        "No active tab is available."
    );
    // Refused/stopped action payloads carrying ok:false must set isError:true while keeping
    // structuredContent; partial saves stay non-error so callers do not blindly repeat Save.
    let refused = super::tool_result(json!({"ok": false, "error": "OCR is already running"}));
    assert_eq!(refused["isError"], true);
    assert_eq!(refused["structuredContent"]["ok"], false);
    let partial = super::tool_result(
        json!({"pendingChangesAfterSave": true, "recoveredChangesNotWritten": true}),
    );
    assert!(partial.get("isError").is_none());
}

#[test]
fn external_callers_see_the_window_and_navigate_by_page() {
    let fake = Fake::new(vec![
        tab("tab-a", "a.pdf", "r1"),
        tab("tab-b", "b.pdf", "r1"),
    ]);
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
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
    assert_eq!(found["structuredContent"]["returnedResults"], 1);
    assert_eq!(found["structuredContent"]["totalAvailableResults"], 1);
    assert_eq!(found["structuredContent"]["results"][0]["pageNumber"], 3);
    assert_eq!(
        found["structuredContent"]["results"][0]["excerpt"]["match"],
        "page 3"
    );
    assert_eq!(
        found["structuredContent"]["options"]["pages"],
        json!([3, 4])
    );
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

fn internal(scopes: &Scopes, session: &str) -> Caller {
    Caller::Internal(
        scopes
            .current(session)
            .map_or_else(Turn::default, |binding| Turn::of(scopes, &binding)),
    )
}

fn bound(scopes: &Scopes, guard: Guard) -> Binding {
    let binding = Binding {
        leave_unsaved: false,
        session: "chat-a".into(),
        turn: scopes.next_turn(),
        window: 1,
        guard,
    };
    scopes.bind(binding.clone());
    binding
}

#[test]
fn an_admitted_write_cannot_follow_the_session_to_a_new_turn() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let scopes = Scopes::default();
    let guard = fake.view.lock().unwrap().tabs[0].guard();
    let first = bound(&scopes, guard.clone());
    let token = scopes.issue(&first.session).unwrap();
    let request = || Caller::Internal(scopes.authenticate(&token).unwrap());
    let client = TestClient::new();
    let cx = client.context(&fake, request());
    scopes.unbind(&first.session, first.turn);
    bound(&scopes, guard);
    let write = json!({"id":"annotation.create_note_at_point","input":{"pageX":0.5,"pageY":0.5}});
    let late = tool(&cx, "evb_run_action", write.clone());
    assert_eq!(late["isError"], true, "{late}");
    assert!(fake.applied.lock().unwrap().is_empty());
    let current = Context {
        caller: request(),
        ..cx
    };
    let accepted = tool(&current, "evb_run_action", write);
    assert_eq!(accepted["structuredContent"]["ok"], true, "{accepted}");
    assert_eq!(fake.applied.lock().unwrap().len(), 1);
}

#[test]
fn an_embedded_turn_sees_and_touches_only_its_own_document() {
    let fake = Fake::new(vec![
        tab("tab-a", "a.pdf", "r1"),
        tab("tab-b", "b.pdf", "r1"),
    ]);
    let client = TestClient::new();
    let scopes = Scopes::default();
    let guard = fake.view.lock().unwrap().tab("tab-a").unwrap().guard();
    let binding = bound(&scopes, guard);
    let cx = client.context(&fake, Caller::Internal(Turn::of(&scopes, &binding)));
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
        caller: Caller::Internal(Turn::default()),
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
        caller: Caller::Internal(Turn::of(&scopes, &binding)),
        ..other
    };
    denied(
        tool(&cx, "evb_read_action", json!({"id": "document.read_pages"})),
        "Another document replaced",
    );
    denied(
        tool(
            &cx,
            "evb_read_resource",
            json!({"uri":"evb://document/tab-a/page-labels"}),
        ),
        "Another document replaced",
    );
    denied(
        tool(
            &cx,
            "evb_run_action",
            json!({"id": "view.go_to_page", "input": {"page": 2}}),
        ),
        "Another document replaced",
    );
    assert!(fake.applied.lock().unwrap().is_empty());
    scopes.unbind("chat-a", binding.turn);
    denied(
        tool(&cx, "evb_workspace_snapshot", json!({})),
        "No active assistant turn",
    );
}

#[test]
fn go_to_page_without_a_tab_moves_only_the_linked_view_it_was_planned_for() {
    use crate::assistant::workspace::PaneView;

    let left = tab("left", "linked.pdf", "r1");
    let mut right = left.clone();
    right.tab_id = "right".into();
    right.pane_id = Some("pane-2".into());
    let fake = Fake::new(vec![left, right]);
    let scopes = Scopes::default();
    let guard = fake.view.lock().unwrap().tab("left").unwrap().guard();
    let binding = bound(&scopes, guard);
    let id = identity();
    let cancel = Cancel::default();
    let cx = Context {
        identity: &id,
        caller: Caller::Internal(Turn::of(&scopes, &binding)),
        workspace: &fake,
        cancel: &cancel,
    };
    // Both panes display the same shared document, but have independent pages.
    {
        let mut views = fake.view.lock().unwrap();
        views.panes[0].tab_ids = vec!["left".into()];
        views.panes.push(PaneView {
            pane_id: "pane-2".into(),
            tab_ids: vec!["right".into()],
            active_tab: Some("right".into()),
        });
        views.active_pane = Some("pane-2".into());
        views.active_tab = Some("right".into());
    }
    let external = Context {
        caller: Caller::External,
        ..cx
    };
    let moved = tool(&external, "evb_go_to_page", json!({"page": 2}));
    assert_eq!(moved["structuredContent"]["tabId"], "right", "{moved}");
    let explicit = tool(
        &cx,
        "evb_run_action",
        json!({"id": "view.go_to_page", "tabId": "left", "input": {"page": 4}}),
    );
    assert_eq!(explicit["structuredContent"]["tabId"], "left", "{explicit}");
    let denied = tool(
        &cx,
        "evb_run_action",
        json!({"id": "view.go_to_page", "tabId": "right", "input": {"page": 1}}),
    );
    assert_eq!(denied["isError"], true, "{denied}");
    assert_eq!(fake.applied.lock().unwrap().len(), 2);

    let result = tool(
        &cx,
        "evb_run_action",
        json!({"id": "view.go_to_page", "input": {"page": 3}}),
    );
    {
        let views = fake.view.lock().unwrap();
        assert_eq!(result["structuredContent"]["tabId"], "left", "{result}");
        assert_eq!(views.tab("left").unwrap().current_page, Some(3));
        assert_eq!(views.tab("right").unwrap().current_page, Some(2));
        assert_eq!(views.active_tab.as_deref(), Some("right"));
        assert_eq!(views.active_pane.as_deref(), Some("pane-2"));
    }
    assert_eq!(
        fake.applied.lock().unwrap().last(),
        Some(&Command::GoToPage {
            tab_id: Some("left".into()),
            page: 3,
        })
    );

    // A replacement after planning still refuses the effect.
    *fake.interleave.lock().unwrap() = Some(Box::new(|views| {
        views.tabs[0].instance = Some(99);
    }));
    let replaced = tool(
        &cx,
        "evb_run_action",
        json!({"id": "view.go_to_page", "input": {"page": 1}}),
    );
    assert_eq!(replaced["isError"], true, "{replaced}");
    assert_eq!(fake.applied.lock().unwrap().len(), 3);
    let views = fake.view.lock().unwrap();
    assert_eq!(views.tab("left").unwrap().current_page, Some(3));
    assert_eq!(views.tab("right").unwrap().current_page, Some(2));
}

#[test]
fn a_late_effect_after_the_user_switches_documents_is_denied() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let client = TestClient::new();
    let scopes = Scopes::default();
    let guard = fake.view.lock().unwrap().tab("tab-a").unwrap().guard();
    let binding = bound(&scopes, guard);
    let cx = client.context(&fake, Caller::Internal(Turn::of(&scopes, &binding)));
    // Planned against a.pdf; the user opens another book in the tab before it lands.
    *fake.interleave.lock().unwrap() = Some(Box::new(|view| {
        let a = view.tabs.iter_mut().find(|t| t.tab_id == "tab-a").unwrap();
        a.instance = Some(42);
        a.content = Some("other".into());
    }));
    let result = tool(&cx, "evb_run_action", json!({"id": "file.save"}));
    assert!(
        result["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("Another document replaced")
    );
    assert!(fake.applied.lock().unwrap().is_empty());
    // An external caller's change is guarded by the snapshot it planned against.
    let external = Context {
        caller: Caller::External,
        ..cx
    };
    *fake.interleave.lock().unwrap() = Some(Box::new(|view| {
        view.tabs[0].content = Some("edited".into());
    }));
    let result = tool(
        &external,
        "evb_run_action",
        json!({"id": "bookmarks.update", "input": {"path": [0], "title": "X"}}),
    );
    assert!(
        result["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("The document changed since this was planned")
    );
    assert!(fake.applied.lock().unwrap().is_empty());
}

#[test]
fn a_turn_goes_on_through_saves_and_reads_what_the_user_changed() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let client = TestClient::new();
    let scopes = Scopes::default();
    let guard = fake.view.lock().unwrap().tab("tab-a").unwrap().guard();
    let binding = bound(&scopes, guard);
    let cx = client.context(&fake, Caller::Internal(Turn::of(&scopes, &binding)));
    let saved = tool(&cx, "evb_run_action", json!({"id": "file.save"}));
    assert_eq!(saved["structuredContent"]["saved"], true, "{saved}");
    // The user edits: the turn reads the document as it is now.
    fake.view.lock().unwrap().tabs[0].content = Some("user-edit".into());
    let read = tool(
        &cx,
        "evb_read_action",
        json!({"id": "document.read_pages", "input": {"pages": [1]}}),
    );
    assert_eq!(
        read["structuredContent"]["pages"][0]["text"],
        "tab-a page 1 at user-edit"
    );
    let shown = tool(
        &cx,
        "evb_run_action",
        json!({"id": "view.go_to_page", "input": {"page": 3}}),
    );
    assert_eq!(shown["structuredContent"]["ok"], true, "{shown}");
    let saved = tool(&cx, "evb_run_action", json!({"id": "file.save"}));
    assert_eq!(saved["structuredContent"]["saved"], true, "{saved}");
    // None of these counts as having planned anew: the next change is still refused.
    assert_eq!(
        scopes.current("chat-a").unwrap().guard.content.as_deref(),
        Some("r1")
    );
}

#[test]
fn a_document_read_finishing_after_its_turn_returns_no_text() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let scopes = Scopes::default();
    let binding = bound(&scopes, fake.view.lock().unwrap().tabs[0].guard());
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::Internal(Turn::of(&scopes, &binding)));
    *fake.after_page_read.lock().unwrap() = Some(Box::new(move |_| {
        scopes.unbind(&binding.session, binding.turn);
    }));
    let read = tool(
        &cx,
        "evb_read_action",
        json!({"id":"document.read_pages","input":{"pages":[1]}}),
    );
    assert_eq!(read["isError"], true, "{read}");
    assert!(!read.to_string().contains("tab-a page 1"));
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
    let client = TestClient::new();
    let scopes = Scopes::default();
    let guard = fake.view.lock().unwrap().tab("tab-a").unwrap().guard();
    let binding = bound(&scopes, guard);
    let cx = client.context(&fake, Caller::Internal(Turn::of(&scopes, &binding)));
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

pub(super) fn applied_actions(fake: &Fake) -> Vec<(String, Value, bool)> {
    fake.applied
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            Command::Action {
                id, input, dry_run, ..
            } => Some((id.clone(), input.clone(), *dry_run)),
            _ => None,
        })
        .collect()
}

#[test]
fn pdf_reads_explain_unavailable_targets() {
    let mut target = tab("tab-a", "a.djvu", "r1");
    target.kind = Kind::Djvu;
    target.total_pages = Some(2);
    for id in [
        "document.inspect_text",
        "document.read_pages",
        "document.search",
    ] {
        let advertised = availability(template(id).unwrap(), Some(&target));
        assert_eq!(advertised["available"], true, "{id}: {advertised}");
    }
    for id in [
        "page_labels.read",
        "annotation.create_text_markup",
        "bookmarks.add",
        "ocr.start",
        "page_ops.crop",
    ] {
        let advertised = availability(template(id).unwrap(), Some(&target));
        assert_eq!(
            advertised["reason"],
            require_pdf(&target).unwrap_err(),
            "{id}"
        );
    }

    let fake = Fake::new(vec![target]);
    fake.page_texts
        .lock()
        .unwrap()
        .insert(1, "Alpha DjVu text".into());
    fake.page_texts.lock().unwrap().insert(2, String::new());
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);

    assert_eq!(
        tool(&cx, "evb_document_readiness", json!({"tabId": "tab-a"}))["structuredContent"]["tabs"]
            [0]["readiness"],
        json!({
            "status": "unknown",
            "reasons": ["Convert to PDF only for editing, annotating, or OCR."],
            "recommendations": [],
        })
    );

    let read = tool(
        &cx,
        "evb_read_document_pages",
        json!({"tabId": "tab-a", "pages": [1, 2]}),
    )["structuredContent"]
        .clone();
    assert_eq!(read["pages"][0]["text"], "Alpha DjVu text");
    assert_eq!(read["pages"][1]["hasText"], false);

    let found = tool(
        &cx,
        "evb_search_document",
        json!({"tabId": "tab-a", "query": "Alpha"}),
    )["structuredContent"]
        .clone();
    assert_eq!(found["returnedResults"], 1);
    assert_eq!(found["results"][0]["pageNumber"], 1);
    assert_eq!(found["originalPath"], "/books/a.djvu");
    assert!(found.get("resolvedPdfPath").is_none());

    let inspected =
        tool(&cx, "evb_inspect_document_text", json!({"tabId": "tab-a"}))["structuredContent"]
            .clone();
    assert_eq!(inspected["textStatus"]["status"], "partial");
    assert_eq!(inspected["textStatus"]["textPageCount"], 1);
    assert!(inspected["textStatus"].get("recommendation").is_none());
    assert_eq!(inspected["recommendations"], json!([]));
    assert!(inspected.get("resolvedPdfPath").is_none());

    let resources = call(&cx, "resources/list", json!({}))["result"]["resources"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        resources
            .iter()
            .any(|item| item["uri"] == "evb://document/tab-a/page/1")
    );
    let page_res = call(
        &cx,
        "resources/read",
        json!({"uri": "evb://document/tab-a/page/1"}),
    );
    assert_eq!(page_res["result"]["contents"][0]["text"], "Alpha DjVu text");
    assert!(
        call(
            &cx,
            "resources/read",
            json!({"uri": "evb://document/tab-a/text-status"}),
        )["result"]["contents"][0]["text"]
            .is_string()
    );

    for call_err in [
        tool(
            &cx,
            "evb_run_action",
            json!({"id": "annotation.create_text_markup", "tabId": "tab-a", "input": {"text": "Alpha", "page": 1}}),
        ),
        tool(
            &cx,
            "evb_run_action",
            json!({"id": "bookmarks.add", "tabId": "tab-a", "input": {"title": "Ch 1", "page": 1}}),
        ),
        tool(
            &cx,
            "evb_read_action",
            json!({"id": "page_labels.read", "tabId": "tab-a"}),
        ),
    ] {
        assert_eq!(call_err["isError"], true);
        assert!(
            call_err["structuredContent"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("djvu document; convert/open it as PDF first."),
            "{call_err}"
        );
    }
    let labels_res = call(
        &cx,
        "resources/read",
        json!({"uri": "evb://document/tab-a/page-labels"}),
    );
    assert!(
        labels_res["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("djvu document; convert/open it as PDF first."),
        "{labels_res}"
    );
}

#[test]
fn every_capability_this_build_runs_is_advertised_available() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    let listed = tool(&cx, "evb_list_capabilities", json!({}));
    let capabilities = listed["structuredContent"]["capabilities"]
        .as_array()
        .unwrap();
    assert_eq!(capabilities.len(), 75);
    for capability in capabilities {
        let id = capability["id"].as_str().unwrap();
        assert_eq!(
            capability["availability"]["available"] == true,
            unavailable(id).is_none(),
            "{id}: {}",
            capability["availability"]
        );
    }
}

#[test]
fn view_capabilities_run_in_their_tab_with_their_input_and_dry_runs_change_nothing() {
    let fake = Fake::new(vec![
        tab("tab-a", "a.pdf", "r1"),
        tab("tab-b", "b.pdf", "r1"),
    ]);
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    let update = json!({"path": [0], "title": "Chapter 1", "revision": 7});
    let done = tool(
        &cx,
        "evb_run_action",
        json!({"id": "toc.update", "tabId": "tab-b", "input": update}),
    );
    assert_eq!(done["structuredContent"]["actionId"], "bookmarks.update");
    assert_eq!(done["structuredContent"]["tabId"], "tab-b");
    let dry = tool(
        &cx,
        "evb_run_action",
        json!({"id": "history.undo", "tabId": "tab-b", "dryRun": true}),
    );
    assert_eq!(dry["structuredContent"]["wouldRun"], true);
    let preview = tool(
        &cx,
        "evb_read_action",
        json!({"id": "bookmarks.preview_tree", "input": {"items": [{"title": "A", "page": 1}]}}),
    );
    assert_eq!(
        preview["structuredContent"]["actionId"],
        "bookmarks.preview_tree"
    );
    assert_eq!(
        applied_actions(&fake),
        [
            ("bookmarks.update".into(), update, false),
            ("history.undo".into(), json!({}), true),
            (
                "bookmarks.preview_tree".into(),
                json!({"items": [{"title": "A", "page": 1}]}),
                false
            ),
        ]
    );
    let views = fake.view.lock().unwrap();
    assert_eq!(
        views.tab("tab-b").unwrap().content.as_deref(),
        Some("r1+bookmarks.update")
    );
    assert_eq!(views.tab("tab-a").unwrap().content.as_deref(), Some("r1"));
}

#[test]
fn an_embedded_write_follows_its_own_successor_and_a_stale_one_changes_nothing() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let client = TestClient::new();
    let scopes = Scopes::default();
    let guard = fake.view.lock().unwrap().tab("tab-a").unwrap().guard();
    let binding = bound(&scopes, guard);
    let cx = client.context(&fake, Caller::Internal(Turn::of(&scopes, &binding)));
    let created = tool(
        &cx,
        "evb_run_action",
        json!({"id": "annotation.place_note", "input": {"pageX": 0.5, "pageY": 0.5}}),
    );
    assert_eq!(
        created["structuredContent"]["actionId"],
        "annotation.create_note_at_point"
    );
    let live = scopes.current("chat-a").unwrap();
    assert_eq!(
        live.guard.content.as_deref(),
        Some("r1+annotation.create_note_at_point")
    );
    // The turn's own undo runs against what its note made of the document.
    let cx = Context {
        caller: internal(&scopes, "chat-a"),
        ..cx
    };
    let undone = tool(&cx, "evb_run_action", json!({"id": "history.undo"}));
    assert_eq!(undone["structuredContent"]["ok"], true);
    // The user edits before the next write lands: it is refused and the tab stays as the user left it.
    *fake.interleave.lock().unwrap() = Some(Box::new(|view| {
        view.tabs[0].content = Some("user-edit".into());
    }));
    let cx = Context {
        caller: internal(&scopes, "chat-a"),
        ..cx
    };
    let before = fake.applied.lock().unwrap().len();
    let stale = tool(
        &cx,
        "evb_run_action",
        json!({"id": "bookmarks.update", "input": {"path": [0], "title": "X"}}),
    );
    assert!(
        stale["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("The document changed since this was planned")
    );
    assert_eq!(fake.applied.lock().unwrap().len(), before);
    assert_eq!(
        fake.view.lock().unwrap().tabs[0].content.as_deref(),
        Some("user-edit")
    );
    assert_eq!(binding.session, "chat-a");
    // Told of the change, the turn repeats the request and it runs: one edit never ends its access.
    let cx = Context {
        caller: internal(&scopes, "chat-a"),
        ..cx
    };
    let again = tool(
        &cx,
        "evb_run_action",
        json!({"id": "bookmarks.update", "input": {"path": [0], "title": "X"}}),
    );
    assert_eq!(again["structuredContent"]["ok"], true, "{again}");
}

#[test]
fn reads_keep_picture_identity_without_advertising_a_pdf_file() {
    for (name, picture) in [("photo.png", true), ("photo", true), ("book.pdf", false)] {
        let mut source = tab("a", name, "r1");
        source.picture_source = picture;
        let fake = Fake::new(vec![source]);
        let client = TestClient::new();
        let cx = client.context(&fake, Caller::External);
        for (tool_name, args) in [
            ("evb_inspect_document_text", json!({})),
            ("evb_search_document", json!({"query":"page"})),
        ] {
            let reply = tool(&cx, tool_name, args);
            let data = &reply["structuredContent"];
            assert_eq!(data["originalPath"], format!("/books/{name}"));
            assert_eq!(data["requestedPath"], data["originalPath"]);
            assert_eq!(
                data.get("resolvedPdfPath"),
                (!picture).then_some(&data["originalPath"])
            );
        }
    }
}

#[test]
fn document_resources_read_through_the_view_and_inspect_text_reports_coverage() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    let toc = call(
        &cx,
        "resources/read",
        json!({"uri": "evb://document/tab-a/toc"}),
    );
    let text: Value =
        serde_json::from_str(toc["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text["tabId"], "tab-a");
    assert_eq!(
        applied_actions(&fake)[0],
        (
            "toc.read".into(),
            json!({"uri": "evb://document/tab-a/toc"}),
            false
        )
    );
    let inspected = tool(&cx, "evb_inspect_document_text", json!({}))["structuredContent"].clone();
    assert_eq!(inspected["textStatus"]["status"], "complete");
    assert_eq!(inspected["textStatus"]["pageCount"], 4);
    assert_eq!(inspected["recommendations"], json!([]));
    assert_eq!(
        inspected["textStatus"]["recommendation"],
        "The check for pages needing OCR is unavailable."
    );
}

#[test]
fn a_text_markup_is_placed_over_the_quads_of_its_match() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let corpus: Value = serde_json::from_str(include_str!("../../selection/engine.json")).unwrap();
    *fake.page_data.lock().unwrap() = Some(corpus["plain"].clone());
    fake.page_texts.lock().unwrap().insert(2, "office".into());
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    let missing = tool(
        &cx,
        "evb_run_action",
        json!({"id": "annotation.mark_text", "input": {"text": "zebra", "page": 2}}),
    );
    assert_eq!(
        missing["structuredContent"]["message"],
        "annotation.create_text_markup could not find occurrence 1 of \"zebra\" on page 2."
    );
    tool(
        &cx,
        "evb_run_action",
        json!({"id": "annotation.mark_text", "input": {"text": "ffi", "page": 2, "markup": "underline"}}),
    );
    let (action, input, _) = applied_actions(&fake).pop().unwrap();
    assert_eq!(action, "annotation.create_text_markup");
    assert_eq!(input["matchedText"], "ffi");
    assert_eq!(input["page"], 2);
    assert!(!input["quads"].as_array().unwrap().is_empty());
}

#[test]
fn text_markup_uses_the_tab_it_read_even_if_the_active_tab_changes() {
    for close in [false, true] {
        let fake = Fake::new(vec![
            tab("tab-a", "a.pdf", "r1"),
            tab("tab-b", "b.pdf", "r2"),
        ]);
        let corpus: Value =
            serde_json::from_str(include_str!("../../selection/engine.json")).unwrap();
        *fake.page_data.lock().unwrap() = Some(corpus["plain"].clone());
        fake.page_texts.lock().unwrap().insert(2, "office".into());
        *fake.after_page_read.lock().unwrap() = Some(Box::new(move |view| {
            view.active_tab = Some("tab-b".into());
            if close {
                view.tabs.remove(0);
            }
        }));
        let client = TestClient::new();
        let cx = client.context(&fake, Caller::External);
        let result = tool(
            &cx,
            "evb_run_action",
            json!({"id": "annotation.mark_text", "input": {"text": "ffi", "page": 2, "markup": "underline"}}),
        );
        let applied = fake.applied.lock().unwrap();
        if close {
            assert_eq!(
                result["structuredContent"]["message"],
                "The active assistant document tab is no longer open."
            );
            assert!(applied.is_empty());
        } else {
            assert_eq!(applied.len(), 1);
            assert_eq!(applied[0].tab(), Some("tab-a"));
        }
    }
}

#[test]
fn read_pages_reports_full_text_length_and_truncated_when_page_exceeds_max_chars() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    fake.page_texts
        .lock()
        .unwrap()
        .insert(1, "abcdefghij".into());
    fake.page_texts
        .lock()
        .unwrap()
        .insert(2, "   \n\nhello".into());
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    let res = tool(
        &cx,
        "evb_read_document_pages",
        json!({"tabId": "tab-a", "pages": [1, 2], "maxCharsPerPage": 4}),
    );
    let pages = res["structuredContent"]["pages"].as_array().unwrap();
    assert_eq!(pages[0]["page"], 1);
    assert_eq!(pages[0]["text"], "abcd");
    assert_eq!(pages[0]["textLength"], 10);
    assert_eq!(pages[0]["charCount"], 10);
    assert_eq!(pages[0]["truncated"], true);
    assert_eq!(pages[0]["hasText"], true);

    assert_eq!(pages[1]["page"], 2);
    assert_eq!(pages[1]["text"], "   \n");
    assert_eq!(pages[1]["textLength"], 10);
    assert_eq!(pages[1]["truncated"], true);
    assert_eq!(
        pages[1]["hasText"], true,
        "hasText must reflect the full page text even if the prefix is whitespace"
    );

    fake.page_texts.lock().unwrap().insert(3, "a".repeat(6005));
    let sample = tool(
        &cx,
        "evb_read_action",
        json!({"id":"document.read_pages","input":{"pages":[1,3],"edgesOnly":true}}),
    );
    let edges = &sample["structuredContent"]["pages"];
    assert_eq!(edges[0]["first"], "abcdefghij");
    assert_eq!(edges[0]["last"], "");
    assert_eq!(edges[1]["first"], "a".repeat(160));
    assert_eq!(edges[1]["last"], "a".repeat(40));
    assert!(edges[1].get("text").is_none());
    let resource = call(
        &cx,
        "resources/read",
        json!({"uri": "evb://document/tab-a/page/3"}),
    );
    let body = resource["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(body.starts_with(&"a".repeat(6000)));
    assert!(
        body.ends_with(
            "[Truncated at 6000 of 6005 characters. Call document.read_pages with pages: [3] and charOffset: 6000 to continue.]"
        ),
        "truncated page resource must explain how to continue: {body}"
    );
}

#[test]
fn page_resource_refuses_pages_outside_the_document() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);

    let last = call(
        &cx,
        "resources/read",
        json!({"uri": "evb://document/tab-a/page/4"}),
    );
    assert_eq!(last["result"]["contents"][0]["text"], "tab-a page 4 at r1");

    let beyond = call(
        &cx,
        "resources/read",
        json!({"uri": "evb://document/tab-a/page/99"}),
    );
    assert_eq!(beyond["error"]["code"], -32603);
    assert!(
        beyond["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Page 99 is outside the document")
    );

    let zero = call(
        &cx,
        "resources/read",
        json!({"uri": "evb://document/tab-a/page/0"}),
    );
    assert_eq!(zero["error"]["code"], -32603);
}

#[test]
fn search_uses_stable_hit_fields_regex_and_25_100_result_limits() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let many_hits = (0..120)
        .map(|i| format!("token-{i:03}"))
        .collect::<Vec<_>>()
        .join(" ");
    fake.page_texts.lock().unwrap().insert(1, many_hits);
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);

    // Default limit is 25; regex is supported and returns structured hit fields.
    let default_res = tool(
        &cx,
        "evb_search_document",
        json!({"tabId": "tab-a", "query": r"token-\d{3}", "useRegex": true, "pages": [1]}),
    );
    let body = &default_res["structuredContent"];
    assert_eq!(body["returnedResults"], 25);
    assert_eq!(body["totalAvailableResults"], 120);
    assert_eq!(body["truncated"], true);
    assert_eq!(body["toolTruncated"], true);
    assert_eq!(body["options"]["useRegex"], true);
    let first = &body["results"][0];
    assert_eq!(first["pageNumber"], 1);
    assert_eq!(first["pageMatchIndex"], 0);
    assert!(first.get("occurrence").is_none());
    assert_eq!(first["matchIndex"], 0);
    assert_eq!(first["startOffset"], 0);
    assert_eq!(first["endOffset"], 9);
    assert_eq!(first["excerpt"]["match"], "token-000");
    assert_eq!(first["excerpt"]["prefix"], false);
    assert_eq!(first["excerpt"]["suffix"], true);

    // Cap is 100 even when caller asks for more.
    let capped = tool(
        &cx,
        "evb_search_document",
        json!({"tabId": "tab-a", "query": "token-", "maxResults": 100, "pages": [1]}),
    );
    assert_eq!(capped["structuredContent"]["returnedResults"], 100);
    assert_eq!(capped["structuredContent"]["truncated"], true);

    // Invalid and nested-repeat regexes are rejected cleanly.
    let invalid = tool(
        &cx,
        "evb_search_document",
        json!({"tabId": "tab-a", "query": "(unclosed", "useRegex": true}),
    );
    assert_eq!(invalid["isError"], true);
    assert!(
        invalid["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("Invalid regular expression")
    );

    let complex = tool(
        &cx,
        "evb_search_document",
        json!({"tabId": "tab-a", "query": "(a+)+", "useRegex": true}),
    );
    assert_eq!(complex["isError"], true);
    assert!(
        complex["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("too complex")
    );
}

#[test]
fn read_pages_and_search_paginate_completely_with_offsets() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    fake.page_texts
        .lock()
        .unwrap()
        .insert(1, "αβγδεζηθικ".into());
    fake.page_texts
        .lock()
        .unwrap()
        .insert(2, "hit-1 hit-2 hit-3 hit-4 hit-5".into());
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);

    // Page text continuation with charOffset reconstructs full multibyte page verbatim.
    let mut assembled = String::new();
    let mut next_char_offset = Some(0u64);
    while let Some(offset) = next_char_offset {
        let res = tool(
            &cx,
            "evb_read_document_pages",
            json!({"tabId": "tab-a", "pages": [1], "maxCharsPerPage": 4, "charOffset": offset}),
        );
        let page = &res["structuredContent"]["pages"][0];
        assert_eq!(page["charOffset"], offset);
        assert_eq!(page["textLength"], 10);
        assembled.push_str(page["text"].as_str().unwrap());
        next_char_offset = page["nextCharOffset"].as_u64();
        assert_eq!(page["truncated"], next_char_offset.is_some());
    }
    assert_eq!(assembled, "αβγδεζηθικ");

    // Offset beyond page end returns empty slice with truncated=false and nextCharOffset=null.
    let past_end = tool(
        &cx,
        "evb_read_document_pages",
        json!({"tabId": "tab-a", "pages": [1], "maxCharsPerPage": 4, "charOffset": 50}),
    );
    let page = &past_end["structuredContent"]["pages"][0];
    assert_eq!(page["text"], "");
    assert_eq!(page["charOffset"], 10);
    assert_eq!(page["returnedChars"], 0);
    assert_eq!(page["truncated"], false);
    assert!(page["nextCharOffset"].is_null());

    // Search continuation with offset yields every match with zero silent cuts.
    let mut collected = Vec::new();
    let mut next_offset = Some(0u64);
    while let Some(offset) = next_offset {
        let res = tool(
            &cx,
            "evb_search_document",
            json!({"tabId": "tab-a", "pages": [2], "query": "hit", "maxResults": 2, "offset": offset}),
        );
        let body = &res["structuredContent"];
        assert_eq!(body["totalAvailableResults"], 5);
        assert_eq!(body["offset"], offset);
        for item in body["results"].as_array().unwrap() {
            collected.push(item["startOffset"].as_u64().unwrap());
        }
        next_offset = body["nextOffset"].as_u64();
        assert_eq!(body["truncated"], next_offset.is_some());
    }
    assert_eq!(collected, [0, 6, 12, 18, 24]);

    // Next-only schema additions also validate through evb_read_action capability dispatch.
    let via_read_action = tool(
        &cx,
        "evb_read_action",
        json!({
            "tabId": "tab-a",
            "id": "document.read_pages",
            "input": {"pages": [1], "maxCharsPerPage": 4, "charOffset": 4}
        }),
    );
    assert_eq!(
        via_read_action["structuredContent"]["pages"][0]["text"],
        "εζηθ"
    );
    let via_search_action = tool(
        &cx,
        "evb_read_action",
        json!({
            "tabId": "tab-a",
            "id": "document.search",
            "input": {"pages": [2], "query": "hit", "maxResults": 2, "offset": 3}
        }),
    );
    assert_eq!(via_search_action["structuredContent"]["offset"], 3);
    assert_eq!(
        via_search_action["structuredContent"]["results"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(via_search_action["structuredContent"]["nextOffset"].is_null());
}

/// A18.01: a request that ends without its own change must not move the turn onto the user's edit.
#[test]
fn a_failed_write_does_not_take_over_the_edit_made_meanwhile() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    let id = identity();
    let scopes = Scopes::default();
    let guard = fake.view.lock().unwrap().tab("tab-a").unwrap().guard();
    let binding = bound(&scopes, guard.clone());
    let caller = || Caller::Internal(Turn::of(&scopes, &binding));
    let write = json!({"id": "bookmarks.update", "input": {"path": [0], "title": "X"}});
    let cancel = Cancel::default();
    let gone = cancel.clone();
    *fake.interleave.lock().unwrap() = Some(Box::new(move |view| {
        view.tabs[0].content = Some("user-edit".into());
        gone.cancel();
    }));
    let cancelled = Context {
        identity: &id,
        caller: caller(),
        workspace: &fake,
        cancel: &cancel,
    };
    tool(&cancelled, "evb_run_action", write.clone());
    assert_eq!(scopes.current("chat-a").unwrap().guard, guard);

    let cancel = Cancel::default();
    let cx = Context {
        identity: &id,
        caller: caller(),
        workspace: &fake,
        cancel: &cancel,
    };
    let refused = tool(&cx, "evb_run_action", write.clone());
    assert!(
        refused["structuredContent"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("The document changed since this was planned")),
        "{refused}"
    );
    assert!(fake.applied.lock().unwrap().is_empty());
    let cx = Context {
        caller: internal(&scopes, "chat-a"),
        ..cx
    };
    let told = tool(&cx, "evb_run_action", write);
    assert_eq!(told["structuredContent"]["ok"], true, "{told}");
}

#[test]
fn unreadable_and_incomplete_pages_report_honest_search_and_read_status() {
    let fake = Fake::new(vec![tab("tab-a", "a.pdf", "r1")]);
    fake.unavailable_pages.lock().unwrap().insert(1);
    fake.page_texts.lock().unwrap().insert(2, "marker".into());
    fake.page_texts.lock().unwrap().insert(3, String::new());
    fake.page_texts
        .lock()
        .unwrap()
        .insert(4, "partial math".into());
    fake.incomplete_pages.lock().unwrap().insert(4);
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);

    let search = tool(
        &cx,
        "evb_search_document",
        json!({"tabId": "tab-a", "query": "missing-term"}),
    )["structuredContent"]
        .clone();
    assert_eq!(search["results"], json!([]));
    assert_eq!(search["textStatus"]["status"], "partial");
    assert_eq!(search["textStatus"]["incompleteText"], true);
    assert_eq!(search["textStatus"]["missingTextPageSample"], json!([1, 3]));

    let read = tool(
        &cx,
        "evb_read_document_pages",
        json!({"tabId": "tab-a", "pages": [1, 2, 3, 4]}),
    )["structuredContent"]
        .clone();
    assert_eq!(read["pages"][0]["textUnavailable"], true);
    assert_eq!(read["pages"][0]["hasText"], false);
    assert!(read["pages"][2].get("textUnavailable").is_none());
    assert_eq!(read["pages"][3]["incompleteText"], true);
    assert_eq!(read["textStatus"]["status"], "partial");
    assert_eq!(read["textStatus"]["incompleteText"], true);
    assert_eq!(read["textStatus"]["unavailableTextPages"], json!([1]));

    let inspected = tool(&cx, "evb_inspect_document_text", json!({}))["structuredContent"].clone();
    assert_eq!(inspected["textStatus"]["status"], "partial");
    assert_eq!(inspected["textStatus"]["incompleteText"], true);
    assert_eq!(inspected["recommendations"], json!([]));
    assert_eq!(
        inspected["textStatus"]["recommendation"],
        "The check for pages needing OCR is unavailable."
    );
    assert_eq!(
        inspected["textStatus"]["unavailableTextPageSample"],
        json!([1])
    );

    let page_res = call(
        &cx,
        "resources/read",
        json!({"uri": "evb://document/tab-a/page/1"}),
    );
    assert_eq!(page_res["error"]["code"], -32603);
    assert!(
        page_res["error"]["message"]
            .as_str()
            .unwrap()
            .contains("could not be read")
    );
}

#[test]
fn truncated_coverage_and_empty_requested_pages_never_report_complete() {
    let truncated_last_page = crate::search::Coverage {
        page_count: 2,
        pages_scanned: 2,
        pages_written: 2,
        truncated: true,
        incomplete_text: false,
        wordless: false,
        missing_text_page_sample: Vec::new(),
    };
    let status = super::text_status(&truncated_last_page, None, &[]);
    assert_eq!(status["status"], "partial");
    assert_eq!(status["scanComplete"], false);

    let empty_requested = super::text_status(&Default::default(), Some(&[]), &[]);
    assert_eq!(empty_requested["status"], "unknown");
}

#[test]
fn capture_delivers_one_image_and_keeps_the_page_metadata() {
    let reply = tool_result(json!({
        "pageNumber": 8, "crop": {"width": 0.5},
        "image": {"mimeType": "image/png", "sizeBytes": 3, "data": "YWJj"}
    }));
    assert_eq!(
        reply["content"][1],
        json!({
            "type": "image", "mimeType": "image/png", "data": "YWJj"
        })
    );
    let text = reply["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("8") && text.contains("3"));
    assert_eq!(reply.to_string().matches("YWJj").count(), 1);
    assert_eq!(reply["structuredContent"]["crop"]["width"], 0.5);
    assert_eq!(reply["structuredContent"]["image"]["sizeBytes"], 3);
}

#[test]
fn external_markup_refuses_a_long_query() {
    refused_markup(
        json!({"text":"x".repeat(2049),"page":1}),
        "Search query is too long.",
    );
}

#[test]
fn external_markup_refuses_a_misspelled_page() {
    refused_markup(json!({"text":"ffi","pgae":2}), "pgae");
}

#[test]
fn external_markup_refuses_a_fractional_occurrence() {
    refused_markup(
        json!({"text":"ffi","occurrence":1.5}),
        "positive whole number",
    );
}

#[test]
fn external_bad_markup_kind_never_defaults_to_highlight() {
    refused_markup(json!({"text":"ffi","markup":3}), "markup");
}

#[test]
fn printed_bookmarks_check_the_heading_on_preview_and_write() {
    let mut document = tab("a", "book.pdf", "r1");
    document.total_pages = Some(35);
    document.page_labels = Some(crate::page_labels::PageLabels::from_report(
        json!([
            {"pageIndex":0,"style":"r"},{"pageIndex":7,"style":"D"},{"pageIndex":30,"style":"D"}
        ]),
        35,
    ));
    let scopes = Scopes::default();
    let binding = bound(&scopes, document.guard());
    let fake = Fake::new(vec![document]);
    fake.page_texts.lock().unwrap().extend([
        (8, "2. Field-notes\nMore text".into()),
        (9, "2. Field-notes\nMore text".into()),
        (10, "See the tidal tables in this volume.".into()),
        (11, String::new()),
        (14, "3. Tídal Tables".into()),
        (21, "FIE-LD NOTES".into()),
    ]);
    let client = TestClient::new();
    let cx = client.context(&fake, internal(&scopes, &binding.session));
    let apply = |id: &str, items: Value| {
        tool(
            &cx,
            if id == "bookmarks.preview_tree" {
                "evb_read_action"
            } else {
                "evb_run_action"
            },
            json!({"id":id,"input":{"bookmarks":items}}),
        )["structuredContent"]
            .clone()
    };
    let bad = apply(
        "bookmarks.apply_plan",
        json!([{"title":"Body","printedPage":"1"},{"title":"End","printedPage":"24"}]),
    );
    let error = bad["message"].as_str().unwrap();
    assert!(
        error.contains("Body")
            && error.contains("[8, 31]")
            && error.contains("End")
            && error.contains("[]"),
        "{error}"
    );
    assert!(fake.bookmarks.lock().unwrap().is_empty());
    let items = json!([{"title":"Field notes","page":8},{"title":"Tidal tables","page":10},
        {"title":"Plate","page":11,"items":[{"title":"Field notes","printedPage":"14"}]}]);
    for id in ["bookmarks.preview_tree", "bookmarks.apply_plan"] {
        let result = apply(id, items.clone());
        let checks = &result["targetChecks"];
        assert_eq!(checks["confirmed"], 1, "{result}");
        assert_eq!(checks["unchecked"], 2);
        assert_eq!(checks["notFoundOnPage"], 1);
        assert_eq!(checks["unconfirmed"][1]["betterPage"], 14);
        assert!(result.get("bookmarks").is_none() && result.get("plan").is_none());
    }
    assert_eq!(
        fake.bookmarks.lock().unwrap()[2]["items"][0]["pageIndex"],
        20
    );
}

#[test]
fn nested_bookmark_update_rejects_a_quoted_page() {
    reject_child(json!({"title":"C","page":"3","items":[{"title":"G","page":4}]}));
}

#[test]
fn nested_bookmark_update_rejects_a_non_object_grandchild() {
    reject_child(json!({"title":"C","page":3,"items":["G"]}));
}

#[test]
fn nested_bookmark_update_rejects_conflicting_page_aliases() {
    reject_child(json!({"title":"C","page":3,"pageNumber":4}));
}

fn reject_child(child: Value) {
    let fake = Fake::new(vec![tab("a", "sample.pdf", "r1")]);
    let items = vec![
        json!({"title":"P","pageIndex":0,"items":[{"title":"C","pageIndex":2,"items":[{"title":"G","pageIndex":3,"items":[]}]}]}),
    ];
    *fake.bookmarks.lock().unwrap() = items.clone();
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    let before = fake.view.lock().unwrap().clone();
    let update = |child: Value| {
        tool(
            &cx,
            "evb_run_action",
            json!({"id":"bookmarks.update","input":{"path":[0],"revision":bookmarks::revision(&items),"items":[child]}}),
        )
    };
    let result = update(child);
    assert_eq!(*fake.bookmarks.lock().unwrap(), items, "{result}");
    assert_eq!(result["isError"], true, "{result}");
    assert!(
        result["structuredContent"]["message"]
            .as_str()
            .unwrap()
            .contains("Child 1"),
        "{result}"
    );
    assert_eq!(*fake.view.lock().unwrap(), before);
    assert!(fake.applied.lock().unwrap().is_empty());
    let good = update(json!({"title":"Heading","items":[{"title":"G","page":4}]}));
    let tree = fake.bookmarks.lock().unwrap();
    assert_eq!(tree[0]["items"][0]["items"][0]["pageIndex"], 3, "{good}");
    assert_eq!(tree[0]["items"][0]["title"], "Heading");
    assert_eq!(fake.applied.lock().unwrap().len(), 1);
}

#[test]
fn scoped_bookmark_depth_requires_the_current_parent_revision() {
    let fake = Fake::new(vec![tab("a", "sample.pdf", "r1")]);
    let mut items = vec![
        json!({"title":"A","pageIndex":0,"items":[{"title":"A child","pageIndex":2,"bold":false,"items":[]}]}),
        json!({"title":"B","pageIndex":1,"items":[{"title":"B child","pageIndex":3,"bold":false,"items":[]}]}),
    ];
    let stale = bookmarks::revision(&items);
    items.swap(0, 1);
    *fake.bookmarks.lock().unwrap() = items.clone();
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    let style = |input: Value| {
        tool(
            &cx,
            "evb_run_action",
            json!({"id":"bookmarks.set_style","input":input}),
        )
    };
    for input in [
        json!({"depth":1,"parentPath":[0],"bold":true,"revision":stale}),
        json!({"depth":1,"parentPath":[0],"bold":true}),
    ] {
        let result = style(input);
        assert_eq!(*fake.bookmarks.lock().unwrap(), items, "{result}");
        assert_eq!(result["isError"], true);
        assert!(fake.applied.lock().unwrap().is_empty());
    }
    let result = style(
        json!({"depth":1,"parentPath":[1],"bold":true,"revision":bookmarks::revision(&items)}),
    );
    {
        let tree = fake.bookmarks.lock().unwrap();
        assert_eq!(tree[0]["items"][0]["bold"], false);
        assert_eq!(tree[1]["items"][0]["bold"], true, "{result}");
    }
    let result = style(json!({"depth":1,"italic":true}));
    assert!(
        fake.bookmarks
            .lock()
            .unwrap()
            .iter()
            .all(|root| root["items"][0]["italic"] == true),
        "{result}"
    );
}

#[test]
fn external_invalid_bookmark_selectors_leave_the_outline_untouched() {
    let items = vec![
        json!({"title":"First","pageIndex":0,"color":"#336699","items":[]}),
        json!({"title":"Second","pageIndex":1,"items":[]}),
    ];
    let revision = bookmarks::revision(&items);
    for (id, input, field) in [
        (
            "bookmarks.update",
            json!({"path":[0],"items":[],"color":"red"}),
            "hex color",
        ),
        (
            "bookmarks.update",
            json!({"path":[0],"items":[],"page":2,"pageIndex":0}),
            "conflicts",
        ),
        (
            "bookmarks.delete_batch",
            json!({"paths":[[-1]],"revision":revision}),
            "paths",
        ),
        (
            "bookmarks.set_style",
            json!({"path":[0],"bold":true}),
            "revision",
        ),
        (
            "bookmarks.set_style",
            json!({"path":[0],"bold":true,"revision":bookmarks::revision(&items[1..])}),
            "revision",
        ),
        (
            "bookmarks.set_style",
            json!({"range":{"from":[0],"to":[1]},"bold":true}),
            "revision",
        ),
        (
            "bookmarks.set_style",
            json!({"path":[0],"bold":true,"revision":revision.to_string()}),
            "revision",
        ),
    ] {
        let fake = Fake::new(vec![tab("a", "sample.pdf", "r1")]);
        *fake.bookmarks.lock().unwrap() = items.clone();
        let client = TestClient::new();
        let cx = client.context(&fake, Caller::External);
        let before = fake.view.lock().unwrap().clone();
        let result = tool(&cx, "evb_run_action", json!({"id":id,"input":input}));
        assert_eq!(*fake.bookmarks.lock().unwrap(), items);
        assert_eq!(*fake.view.lock().unwrap(), before, "{result}");
        assert!(fake.applied.lock().unwrap().is_empty());
        assert!(
            result["structuredContent"]["message"]
                .as_str()
                .unwrap()
                .contains(field),
            "{result}"
        );
        let valid =
            json!({"id":"bookmarks.delete_batch","input":{"paths":[[0]],"revision":revision}});
        let removed = tool(&cx, "evb_run_action", valid);
        assert_eq!(*fake.bookmarks.lock().unwrap(), items[1..], "{removed}");
    }
}

fn refused_markup(input: Value, expected: &str) {
    let fake = Fake::new(vec![tab("a", "sample.pdf", "before")]);
    let corpus: Value = serde_json::from_str(include_str!("../../selection/engine.json")).unwrap();
    *fake.page_data.lock().unwrap() = Some(corpus["plain"].clone());
    fake.page_texts.lock().unwrap().insert(1, "office".into());
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    let before = fake.view.lock().unwrap().clone();
    let result = tool(
        &cx,
        "evb_run_action",
        json!({"id":"annotation.mark_text","input":input}),
    );
    assert_eq!(*fake.view.lock().unwrap(), before, "{result}");
    assert!(fake.applied.lock().unwrap().is_empty(), "{result}");
    let message = result["structuredContent"]["message"].as_str().unwrap();
    assert!(message.contains(expected), "{message}");
}

#[test]
fn external_page_and_occurrence_are_positive_whole_numbers() {
    let fake = Fake::new(vec![tab("a", "sample.pdf", "r1")]);
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    for n in [json!(2.7), json!(0), json!(-3), json!("2.7")] {
        for (name, args) in [
            ("evb_go_to_page", json!({"page":n})),
            (
                "evb_run_action",
                json!({"id":"view.go_to_page","input":{"page":n}}),
            ),
            (
                "evb_run_action",
                json!({"id":"annotation.mark_text","input":{"text":"ffi","occurrence":n}}),
            ),
        ] {
            let result = tool(&cx, name, args);
            assert!(
                result["structuredContent"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("positive whole number")),
                "{result}"
            );
        }
    }
    assert!(fake.applied.lock().unwrap().is_empty());
    for n in [json!(2.0), json!("2")] {
        assert_eq!(
            tool(&cx, "evb_go_to_page", json!({"page":n}))["structuredContent"]["page"],
            2
        );
        let call = json!({"id":"annotation.mark_text","input":{"text":"ffi","occurrence":n}});
        assert_eq!(
            validate_tool("evb_run_action", &call).unwrap()["input"]["occurrence"],
            2
        );
    }
}

#[test]
fn every_input_schema_uses_supported_keywords() {
    fn visit(schema: &Value) {
        for (key, value) in schema.as_object().unwrap() {
            match key.as_str() {
                "properties" => value.as_object().unwrap().values().for_each(visit),
                "allOf" | "anyOf" | "oneOf" => value.as_array().unwrap().iter().for_each(visit),
                "additionalProperties" if value.is_boolean() => {}
                "items" | "additionalProperties" | "if" | "then" => visit(value),
                "pattern" => assert_eq!(value, r"\S"),
                "propertyNames" => assert_eq!(*value, json!({"type":"string"})),
                "type" | "const" | "minimum" | "maximum" | "minItems" | "maxItems"
                | "uniqueItems" | "required" | "description" | "enum" => {}
                _ => panic!("Unsupported MCP schema keyword: {key}"),
            }
        }
    }
    for tool in &contract().tools {
        visit(&tool["inputSchema"]);
    }
}

#[test]
fn action_constraints_reject_incomplete_or_ambiguous_writes() {
    for (id, input) in [
        ("annotation.delete", json!({"stableKey":"  "})),
        ("bookmarks.set_style", json!({"path":[0]})),
        ("bookmarks.delete_batch", json!({"paths":[[]],"revision":1})),
        ("ocr.start", json!({"languages":["eng","eng"]})),
        (
            "ocr.start",
            json!({"languages":["eng","fra","spa","por","ita"]}),
        ),
        ("ocr.start", json!({"supersessionPolicy":"replace-all"})),
    ] {
        assert!(
            validate_tool("evb_run_action", &json!({"id":id,"input":input})).is_err(),
            "{id} {input}"
        );
    }
}

#[test]
fn external_markup_refuses_positions_from_before_a_page_removal() {
    let fake = Fake::new(vec![tab("a", "sample.pdf", "before")]);
    let corpus: Value = serde_json::from_str(include_str!("../../selection/engine.json")).unwrap();
    *fake.page_data.lock().unwrap() = Some(corpus["plain"].clone());
    fake.page_texts.lock().unwrap().insert(1, "office".into());
    let mut after = fake.view.lock().unwrap().clone();
    after.tabs[0].content = Some("after page removal".into());
    after.tabs[0].total_pages = Some(3);
    let changed = after.clone();
    *fake.after_page_read.lock().unwrap() = Some(Box::new(move |view| *view = changed));
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    let result = tool(
        &cx,
        "evb_run_action",
        json!({"id":"annotation.mark_text","input":{"text":"ffi","page":1}}),
    );
    assert!(fake.applied.lock().unwrap().is_empty(), "{result}");
    assert_eq!(*fake.view.lock().unwrap(), after);
    let message = result["structuredContent"]["message"].as_str().unwrap();
    assert!(message.contains("document changed"), "{message}");
}

#[test]
fn external_read_and_search_refuse_invalid_scopes_before_serving_pages() {
    let fake = Fake::new(vec![tab("a", "sample.pdf", "before")]);
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    for name in ["evb_read_document_pages", "evb_search_document"] {
        let call = |mut input: Value| {
            if name == "evb_search_document" {
                input["query"] = "page".into();
            }
            tool(&cx, name, input)
        };
        for input in [
            json!({"pages":[]}),
            json!({"pages":[0,2.9,999]}),
            json!({"pages":[1,2.9]}),
            json!({"pages":[1,5]}),
            json!({"startPage":0}),
            json!({"endPage":2.5}),
            json!({"startPage":3,"endPage":2}),
        ] {
            let result = call(input);
            assert_eq!(result["isError"], true, "{name} {result}");
            assert!(result["structuredContent"].get("pages").is_none());
            assert!(result["structuredContent"].get("results").is_none());
        }
        let default = call(json!({}));
        if name == "evb_search_document" {
            assert_eq!(default["structuredContent"]["totalAvailableResults"], 4);
        } else {
            assert_eq!(default["structuredContent"]["returnedPageCount"], 1);
        }
    }
}

#[test]
fn external_aliases_must_agree_before_changing_the_document() {
    for input in [
        json!({"text":"ffi","page":1,"pageNumber":2}),
        json!({"text":"ffi","markup":"underline","tool":"highlight"}),
        json!({"text":"ffi","matchCase":false,"caseSensitive":true}),
        json!({"text":"ffi","selectionText":"office"}),
        json!({"text":"ffi","markup":"underline","kind":"highlight"}),
    ] {
        refused_markup(input, "conflicts");
    }
    let fake = Fake::new(vec![tab("a", "one.pdf", "r1"), tab("b", "two.pdf", "r2")]);
    let client = TestClient::new();
    let cx = client.context(&fake, Caller::External);
    let before = fake.view.lock().unwrap().clone();
    for call in [
        json!({"id":"view.go_to_page","tabId":"a","input":{"tabId":"b","page":2}}),
        json!({"id":"annotation.update_note","input":{"id":"n","note":"a","noteText":"b"}}),
    ] {
        let result = tool(&cx, "evb_run_action", call);
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(*fake.view.lock().unwrap(), before);
        assert!(fake.applied.lock().unwrap().is_empty());
    }
    for call in [
        json!({"id":"view.go_to_page","tabId":"a","input":{"tabId":"a","page":2}}),
        json!({"id":"annotation.mark_text","input":{"selectionText":"ffi","page":1,"pageNumber":1.0,"tool":"highlight","kind":"highlight","caseSensitive":true,"matchCase":true}}),
        json!({"id":"annotation.update_note","input":{"id":"n","note":"a","noteText":"a"}}),
        json!({"id":"annotation.create_shape","input":{"kind":"line","x":0.2,"y":0.3}}),
    ] {
        validate_tool("evb_run_action", &call).unwrap();
    }
}

#[test]
fn stop_save_markup_cannot_borrow_the_following_turn() {
    let fake = Fake::new(vec![tab("a", "book.pdf", "r1")]);
    let corpus: Value = serde_json::from_str(include_str!("../../selection/engine.json")).unwrap();
    *fake.page_data.lock().unwrap() = Some(corpus["plain"].clone());
    fake.page_texts.lock().unwrap().insert(2, "office".into());
    let scopes = Scopes::default();
    let binding = bound(&scopes, fake.view.lock().unwrap().tabs[0].guard());
    let client = TestClient::new();
    let cx = client.context(&fake, internal(&scopes, "chat-a"));
    *fake.after_page_read.lock().unwrap() = Some(Box::new(move |_| {
        scopes.unbind("chat-a", binding.turn);
        bound(&scopes, binding.guard);
    }));
    let result = tool(
        &cx,
        "evb_run_action",
        json!({"id":"annotation.mark_text","input":{"page":2,"text":"ffi","markup":"underline"}}),
    );
    assert!(fake.after_page_read.lock().unwrap().is_none(), "{result}");
    assert!(fake.applied.lock().unwrap().is_empty(), "{result}");
    assert_eq!(result["isError"], true);
}

#[test]
fn stop_save_read_cannot_return_after_stop() {
    let fake = Fake::new(vec![tab("a", "book.pdf", "r1")]);
    let scopes = Scopes::default();
    let binding = bound(&scopes, fake.view.lock().unwrap().tabs[0].guard());
    let client = TestClient::new();
    let cx = client.context(&fake, internal(&scopes, "chat-a"));
    *fake.interleave.lock().unwrap() =
        Some(Box::new(move |_| scopes.unbind("chat-a", binding.turn)));
    let result = tool(&cx, "evb_read_action", json!({"id":"annotation.list"}));
    assert!(fake.interleave.lock().unwrap().is_none(), "{result}");
    assert_eq!(result["isError"], true, "{result}");
    assert!(result["structuredContent"].get("currentPage").is_none());
}

#[test]
fn stop_save_resolves_before_switching_documents() {
    save_after_switch(false);
}

#[test]
fn stop_save_keeps_the_linked_view() {
    save_after_switch(true);
}

fn save_after_switch(linked: bool) {
    let mut left = tab("left", "book.pdf", "r1");
    left.dirty = true;
    let mut right = if linked {
        left.clone()
    } else {
        tab("right", "other.pdf", "r2")
    };
    right.tab_id = "right".into();
    right.dirty = true;
    let fake = Fake::new(vec![left, right]);
    let scopes = Scopes::default();
    bound(&scopes, fake.view.lock().unwrap().tabs[0].guard());
    let client = TestClient::new();
    let cx = client.context(&fake, internal(&scopes, "chat-a"));
    *fake.interleave.lock().unwrap() =
        Some(Box::new(|view| view.active_tab = Some("right".into())));
    let result = tool(&cx, "evb_run_action", json!({"id":"file.save"}));
    assert_eq!(result["structuredContent"]["saved"], true, "{result}");
    assert_eq!(fake.applied.lock().unwrap()[0].tab(), Some("left"));
    let view = fake.view.lock().unwrap();
    assert_eq!(view.active_tab.as_deref(), Some("right"));
    assert!(!view.tabs[0].dirty && view.tabs[1].dirty);
}

#[test]
fn stop_save_guard_rejects_another_view_of_the_same_document() {
    let left = tab("left", "book.pdf", "r1");
    let mut right = left.clone();
    right.tab_id = "right".into();
    assert!(left.guard().check_document(Some(&right)).is_err());
}
#[test]
fn receipt_markup_cannot_borrow_a_concurrent_writes_revision() {
    let fake = Fake::new(vec![tab("a", "book.pdf", "r1")]);
    let corpus: Value = serde_json::from_str(include_str!("../../selection/engine.json")).unwrap();
    *fake.page_data.lock().unwrap() = Some(corpus["plain"].clone());
    fake.page_texts.lock().unwrap().insert(2, "office".into());
    let scopes = Scopes::default();
    let binding = bound(&scopes, fake.view.lock().unwrap().tabs[0].guard());
    let client = TestClient::new();
    let cx = client.context(&fake, internal(&scopes, "chat-a"));
    *fake.after_page_read.lock().unwrap() = Some(Box::new(move |view| {
        view.tabs[0].content = Some("other-write".into());
        assert!(Turn::of(&scopes, &binding).adopt(&binding, &view.tabs[0].guard()));
    }));
    let result = tool(
        &cx,
        "evb_run_action",
        json!({"id":"annotation.mark_text","input":{"page":2,"text":"ffi","markup":"underline"}}),
    );
    assert!(fake.after_page_read.lock().unwrap().is_none(), "{result}");
    assert!(fake.applied.lock().unwrap().is_empty(), "{result}");
    assert_eq!(result["isError"], true);
}
