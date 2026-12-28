use super::*;

// Inspect only the synthetic file's access rules. Use SIDs so the test is independent of language.
fn check_private(path: &Path) {
    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r#"
            $ErrorActionPreference = 'Stop'
            $acl = Get-Acl -LiteralPath $env:TEST_TOKEN_PATH
            if (!$acl.AreAccessRulesProtected) { throw 'DACL is unprotected' }
            $acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier]) |
                ForEach-Object {
                    if ($_.IsInherited -or $_.AccessControlType -ne 'Allow' -or
                        $_.FileSystemRights -ne 'FullControl') { throw 'unexpected grant' }
                    $_.IdentityReference.Value
                } | Sort-Object
        "#,
        ])
        .env("TEST_TOKEN_PATH", path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["S-1-3-4", "S-1-5-18", "S-1-5-32-544"]
    );
}

#[test]
fn new_and_existing_tokens_exclude_inherited_grants_and_keep_the_client_value() {
    let profile = tempfile::tempdir().unwrap();
    let path = path(profile.path());
    let first = ensure(profile.path()).unwrap();
    check_private(&path);
    fs::remove_file(&path).unwrap();
    fs::write(&path, &first).unwrap();
    assert_eq!(ensure(profile.path()).unwrap(), first);
    check_private(&path);
    assert_eq!(fs::read_to_string(&path).unwrap().trim(), first);
}

#[test]
fn a_volume_without_persistent_acls_is_refused_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    let error = windows::create(&path, |_| Ok(0)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    assert_eq!(fs::metadata(path).unwrap().len(), 0);
}
