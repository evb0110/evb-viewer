fn main() {
    let file = "../../desktop/src/assistant/mcp/contract.json";
    println!("cargo:rerun-if-changed={file}");
    let out = std::process::Command::new("gzip")
        .args(["-c", file])
        .output()
        .unwrap();
    assert!(out.status.success());
    std::fs::write(
        format!("{}/mcp_contract.json.gz", std::env::var("OUT_DIR").unwrap()),
        out.stdout,
    )
    .unwrap();
}
