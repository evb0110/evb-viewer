#[test]
fn save_mutations_decodes_geometry_updates() {
    let (mutations, _) = crate::wasm::parse_wasm_mutation_payload(
        br#"{"modifiedAt":"D:20260831120000Z","geometryUpdates":[{"objectNumber":42,"generationNumber":0,"pageIndex":1,"markerRect":{"left":0.1,"top":0.2,"width":0.01,"height":0.01}}]}"#,
    ).unwrap();
    assert_eq!(mutations.geometry_updates.len(), 1);
}

#[test]
fn deepest_bookmark_keeps_a_nested_action_through_byte_and_file_admission() {
    let mut action = serde_json::json!({"name": "URI"});
    for _ in 0..16 {
        action = serde_json::json!({"dict": [["K", action]]});
    }
    let mut item = serde_json::json!({"title":"Leaf", "pageIndex":null, "originalAction":action, "items":[]});
    for _ in 1..64 {
        item = serde_json::json!({"title":"Parent", "pageIndex":null, "items":[item]});
    }
    let source = serde_json::to_vec(&serde_json::json!({"bookmarks":{"totalPages":1,"untitledLabel":"Untitled","items":[item]}})).unwrap();
    let path = temp_pdf_path("action-depth");
    fs::write(&path, &source).unwrap();
    let bytes = read_native_mutations_bytes(&source);
    let file = read_native_mutations(&path);
    fs::remove_file(path).unwrap();
    assert!(bytes.is_ok(), "{}", bytes.err().unwrap());
    assert!(file.is_ok(), "{}", file.err().unwrap());
}
