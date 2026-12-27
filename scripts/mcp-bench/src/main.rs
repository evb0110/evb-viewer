#![allow(dead_code, unused_imports)]
use serde_json::{Value, json};
use std::io::{self, Write};
#[path = "../../../desktop/src/assistant/mcp/mod.rs"]
pub mod mcp;
#[path = "../../../desktop/src/assistant/scope.rs"]
pub mod scope;
#[path = "../../../desktop/src/assistant/workspace.rs"]
pub mod workspace;
mod assistant {
    pub use crate::workspace;
}
mod token {
    pub fn generate() -> std::io::Result<String> {
        unreachable!()
    }
}
mod http {
    pub struct Cancel;
    impl Cancel {
        pub fn is_cancelled(&self) -> bool {
            false
        }
    }
}
mod application {
    pub fn ending(_: &std::path::Path) -> Option<&str> {
        Some("pdf")
    }
}
mod djvu {
    pub fn is_djvu(_: &std::path::Path) -> bool {
        false
    }
}
mod shell {
    pub mod settings {
        pub fn normalize_hex_rgb_opt(v: &str) -> Option<String> {
            Some(v.into())
        }
    }
}
mod selection {
    use super::*;
    pub struct Inventory(Value);
    impl Inventory {
        pub fn from_data(v: Value) -> Result<Self, String> {
            Ok(Self(v))
        }
        pub fn markup_quads(&mut self, h: &search::Hit) -> Option<Vec<[f64; 8]>> {
            serde_json::from_value(self.0.get(&h.excerpt.matched)?.clone()).ok()
        }
    }
}
mod page_labels {
    use super::*;
    #[derive(Clone, Debug, PartialEq)]
    pub struct PageLabels(pub Value);
    impl PageLabels {
        pub fn agent_snapshot(&self, _: usize) -> Value {
            self.0.clone()
        }
    }
}
mod search {
    pub mod text {
        pub const BROKEN_LINE: char = '\u{ad}';
        pub fn joined(s: &str) -> &str {
            s
        }
    }
    pub struct Query {
        pub text: String,
        pub match_case: bool,
        pub whole_word: bool,
        pub use_regex: bool,
    }
    impl Query {
        pub fn admissible(&self) -> Result<(), &'static str> {
            Ok(())
        }
    }
    pub struct Hit {
        pub page_number: u32,
        pub page_match_index: usize,
        pub match_index: usize,
        pub start_offset: usize,
        pub end_offset: usize,
        pub excerpt: Excerpt,
    }
    pub struct Excerpt {
        pub prefix: bool,
        pub suffix: bool,
        pub before: String,
        pub matched: String,
        pub after: String,
    }
    pub struct Coverage {
        pub page_count: u32,
        pub pages_scanned: u32,
        pub pages_written: u32,
        pub truncated: bool,
        pub incomplete_text: bool,
        pub missing_text_page_sample: Vec<u32>,
    }
}
use http::Cancel;
use workspace::*;
fn read() -> Value {
    let mut s = String::new();
    if io::stdin().read_line(&mut s).unwrap() == 0 {
        std::process::exit(0)
    }
    serde_json::from_str(&s).unwrap()
}
fn ask(v: Value) -> Value {
    println!("{v}");
    io::stdout().flush().unwrap();
    read()
}
#[path = "../../../desktop/src/page_range.rs"]
mod page_range;
#[path = "../../../desktop/src/viewport/agent/rotation.rs"]
mod rotation;

struct Pdf;
impl Workspace for Pdf {
    fn view(&self, _: Option<u64>, _: &Cancel) -> Result<WorkspaceView, String> {
        let v = ask(json!(["view"]));
        let t = TabView {
            tab_id: "tab-1".into(),
            pane_id: Some("pane-1".into()),
            file_name: Some("sample.pdf".into()),
            path: Some("/bench/sample.pdf".into()),
            kind: Kind::Pdf,
            dirty: v["dirty"] == true,
            saving: false,
            opening: false,
            open_error: false,
            current_page: v["page"].as_u64(),
            total_pages: Some(12),
            page_labels: Some(page_labels::PageLabels(v["labels"].clone())),
            instance: Some(1),
            content: Some(v["rev"].to_string()),
            reopening: false,
        };
        Ok(WorkspaceView {
            window: 1,
            active_pane: t.pane_id.clone(),
            active_tab: Some(t.tab_id.clone()),
            panes: vec![PaneView {
                pane_id: "pane-1".into(),
                tab_ids: vec![t.tab_id.clone()],
                active_tab: Some(t.tab_id.clone()),
            }],
            tabs: if v["second"] == true {
                let mut other = t.clone();
                other.tab_id = "tab-2".into();
                other.instance = Some(2);
                other.path = Some("/other/sample.pdf".into());
                vec![t, other]
            } else {
                vec![t]
            },
            recent: vec![],
        })
    }
    fn run(
        &self,
        _: Option<u64>,
        cmd: Command,
        g: Option<Guard>,
        _: &scope::Turn,
        c: &Cancel,
    ) -> Result<Outcome, Failure> {
        if let Some(g) = g {
            g.check(self.view(None, c)?.tabs.first(), &cmd)?;
        }
        let a = match cmd {
            Command::Action {
                id, input, dry_run, ..
            } if matches!(
                id.as_str(),
                "page_ops.rotate_cw_selected" | "page_ops.rotate_ccw_selected"
            ) =>
            {
                // The fixture has twelve pages and selected thumbnails 2 and 8.
                let plan = rotation::Rotation::plan(
                    input.as_object().unwrap(),
                    id == "page_ops.rotate_cw_selected",
                    12,
                    || vec![1, 7],
                )?;
                json!(["turn", plan.reply(), dry_run])
            }
            Command::Action {
                id, input, dry_run, ..
            } => json!([id, input, dry_run]),
            Command::GoToPage { page, .. } => json!(["view.go_to_page",{"page":page}]),
            Command::Save { .. } => json!(["file.save", {}]),
            _ => return Err("unavailable".into()),
        };
        let result = if a[0].as_str().unwrap().starts_with("bookmarks.") || a[0] == "toc.read" {
            book(&a)?
        } else {
            ask(a)
        };
        if let Some(e) = result["error"].as_str() {
            return Err(e.into());
        }
        Ok(Outcome {
            result,
            successor: Some(self.view(None, c)?.tabs[0].guard()),
        })
    }
    fn read_pages(&self, _: &TabView, p: &[u64], _: &Cancel) -> Result<Vec<PageTextRead>, String> {
        let v = ask(json!(["text", p]));
        Ok(p.iter()
            .enumerate()
            .map(|(i, &page)| PageTextRead {
                page,
                text: v[i].as_str().unwrap().into(),
                ..Default::default()
            })
            .collect())
    }
    fn read_page_data(&self, _: &TabView, p: u64, _: &Cancel) -> Result<Value, String> {
        Ok(ask(json!(["data", p])))
    }
    fn search(
        &self,
        _: &TabView,
        q: search::Query,
        p: Option<&[u32]>,
        r: std::ops::Range<usize>,
        _: &Cancel,
    ) -> Result<SearchWindow, String> {
        let v = ask(json!([
            "search",
            q.text,
            p,
            q.match_case,
            q.whole_word,
            q.use_regex
        ]));
        let h = v.as_array().ok_or("unsupported search")?;
        let results = h
            .iter()
            .enumerate()
            .filter(|(i, _)| r.contains(i))
            .map(|(i, x)| search::Hit {
                page_number: x[0].as_u64().unwrap() as u32,
                page_match_index: x[1].as_u64().unwrap() as usize,
                match_index: i,
                start_offset: x[2].as_u64().unwrap() as usize,
                end_offset: x[3].as_u64().unwrap() as usize,
                excerpt: search::Excerpt {
                    prefix: false,
                    suffix: false,
                    before: x[4].as_str().unwrap().into(),
                    matched: x[5].as_str().unwrap().into(),
                    after: x[6].as_str().unwrap().into(),
                },
            })
            .collect();
        Ok(SearchWindow {
            results,
            total_available: h.len(),
            truncated: h.len() > r.end,
            coverage: None,
        })
    }
}
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--contract") {
        let contract = mcp::contract();
        println!(
            "{}",
            json!({"rolePrompt": contract.role_prompt, "assistantTools": contract.assistant_tools, "tools": contract.tools.iter().map(|t| json!({"name": t["name"]})).collect::<Vec<_>>()})
        );
        return;
    }
    let id = mcp::Identity {
        name: "evb_viewer".into(),
        title: "EVB Viewer".into(),
        app_name: "EVB Viewer".into(),
        version: "0.2.0".into(),
        is_packaged: true,
        user_data_path: None,
        port: 38671,
    };
    let scopes = scope::Scopes::default();
    scopes.bind(scope::Binding {
        session: "s".into(),
        window: 1,
        turn: 1,
        guard: Pdf.view(None, &Cancel).unwrap().tabs[0].guard(),
    });
    let cx = mcp::Context {
        identity: &id,
        caller: mcp::Caller::Internal {
            scopes,
            session: "s".into(),
        },
        workspace: &Pdf,
        cancel: &Cancel,
    };
    loop {
        let request = read();
        let reply = mcp::process(&request, &cx);
        println!("{}", json!({"reply":reply}));
    }
}

fn book(a: &Value) -> Result<Value, String> {
    use mcp::bookmarks::*;
    let items = ask(json!(["outline"]));
    let o = Outline {
        items: items.as_array().unwrap(),
        total: 12,
        dirty: false,
        untitled: "Untitled",
    };
    let id = a[0].as_str().unwrap();
    let input = a[1].as_object().unwrap();
    if id == "bookmarks.preview_tree" {
        return Ok(plan(&o, input, id)?.1);
    }
    if id == "bookmarks.read" || id == "toc.read" {
        return Ok(Value::Object(read(&o)));
    }
    if a[2] == true {
        parse(id, input)?;
        return Ok(json!({"wouldRun":true}));
    }
    let w = write(&o, id, input)?;
    let mut r = if let Some(items) = w.next {
        let ack = ask(json!(["set_outline", items]));
        if ack["error"].is_string() {
            return Ok(ack);
        }
        read(&Outline {
            items: &items,
            dirty: true,
            ..o
        })
    } else {
        read(&o)
    };
    r.extend(w.extra);
    Ok(Value::Object(r))
}
