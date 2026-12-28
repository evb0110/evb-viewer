use super::*;
use crate::assistant::{http::Cancel, server, workspace::double::Fake};
use crate::store::drill::testing as hooks;
use std::{os::windows::fs::OpenOptionsExt, process::Command, sync::Arc, time::Duration};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

// Use synthetic files, with well-known SIDs independent of the Windows language.
fn powershell(path: &Path, script: &str) {
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!(
            r#"
            $ErrorActionPreference = 'Stop'
            $path = $env:TEST_TOKEN_PATH
            $user = [System.Security.Principal.WindowsIdentity]::GetCurrent().User.Value
            {script}
        "#
        ))
        .env("TEST_TOKEN_PATH", path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

fn check_private(path: &Path) {
    powershell(
        path,
        r#"
        $acl = Get-Acl -LiteralPath $path
        if (!$acl.AreAccessRulesProtected) { throw 'DACL is unprotected' }
        $actual = $acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier]) |
            ForEach-Object {
                if ($_.IsInherited -or $_.AccessControlType -ne 'Allow' -or
                    $_.FileSystemRights -ne 'FullControl') { throw 'unexpected grant' }
                $_.IdentityReference.Value
            }
        $expected = @($user, 'S-1-5-18', 'S-1-5-32-544')
        if (Compare-Object $expected $actual) { throw 'wrong account permissions' }
    "#,
    );
}

fn private_parent(path: &Path) {
    fs::create_dir(path).unwrap();
    powershell(
        path,
        r#"
        $acl = Get-Acl -LiteralPath $path
        $acl.SetSecurityDescriptorSddlForm("D:P(A;OICI;FA;;;$user)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)", [System.Security.AccessControl.AccessControlSections]::Access)
        Set-Acl -LiteralPath $path -AclObject $acl
    "#,
    );
}

#[test]
fn inherited_private_token_is_protected_once_without_changing_its_value() {
    let profile = tempfile::tempdir().unwrap();
    let path = path(profile.path());
    private_parent(path.parent().unwrap());
    let first = generate().unwrap();
    fs::write(&path, &first).unwrap();
    powershell(
        &path,
        r#"
        if (!(Get-Acl -LiteralPath $path).Access[0].IsInherited) { throw 'expected inheritance' }
    "#,
    );
    assert_eq!(ensure(profile.path()).unwrap(), first);
    check_private(&path);
    let _held = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)
        .unwrap();
    assert_eq!(ensure(profile.path()).unwrap(), first);
}

#[test]
fn fresh_and_rotated_tokens_grant_the_user_explicit_access() {
    let profile = tempfile::tempdir().unwrap();
    let path = path(profile.path());
    let first = ensure(profile.path()).unwrap();
    check_private(&path);
    powershell(
        &path,
        r#"
        $acl = Get-Acl -LiteralPath $path
        $acl.SetSecurityDescriptorSddlForm("D:P(A;;FA;;;$user)(A;;FR;;;WD)", [System.Security.AccessControl.AccessControlSections]::Access)
        Set-Acl -LiteralPath $path -AclObject $acl
    "#,
    );
    let new = ensure(profile.path()).unwrap();
    assert_ne!(new, first);
    check_private(&path);
    assert_eq!(fs::read_to_string(&path).unwrap().trim(), new);
    assert_eq!(ensure(profile.path()).unwrap(), new);
}

#[test]
fn a_volume_without_persistent_acls_is_refused_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(FILE);
    let error = windows::create(&path, |_| Ok(0)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    assert_eq!(fs::metadata(path).unwrap().len(), 0);
}

thread_local! {
    // Stand in for a filesystem that changes the requested permissions at creation.
    pub(super) static CREATED_DACL: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

#[test]
fn a_shared_or_unprotected_new_file_never_receives_key_bytes() {
    let profile = tempfile::tempdir().unwrap();
    let dir = profile.path().join(DIRECTORY);
    private_parent(&dir);
    for (name, dacl) in [("shared", "D:P(A;;FR;;;WD)"), ("inheriting", "D:")] {
        let file = dir.join(name);
        CREATED_DACL.set(Some(dacl));
        let result = write_new(&file, &generate().unwrap());
        assert_eq!(fs::metadata(&file).unwrap().len(), 0, "{name}");
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}

fn start(profile: &Path) -> io::Result<server::Running> {
    server::start_external(
        &Cancel::default(),
        profile,
        0,
        Duration::ZERO,
        None,
        Arc::new(Fake::new(Vec::new())),
    )
}

#[test]
fn a_failed_security_query_refuses_start_and_retry_reuses_the_original_key() {
    let profile = tempfile::tempdir().unwrap();
    let file = path(profile.path());
    let token = ensure(profile.path()).unwrap();
    // A replacement with even the same value would add a newline.
    fs::write(&file, token.as_bytes()).unwrap();
    let mut fail = true;
    hooks::on("mcp-token-query", move || {
        if std::mem::take(&mut fail) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    });
    let result = start(profile.path());
    hooks::clear();
    let Err(error) = result else {
        panic!("server started after a failed access list query")
    };
    assert!(
        error
            .get_ref()
            .is_some_and(|e| e.is::<windows::TokenStorage>())
    );
    assert_eq!(fs::read(file).unwrap(), token.as_bytes());
    assert_eq!(start(profile.path()).unwrap().token, Some(token));
}

#[test]
fn a_published_file_that_loses_privacy_cannot_start_the_server() {
    let profile = tempfile::tempdir().unwrap();
    let path = path(profile.path());
    let mut published = false;
    hooks::on("mcp-token-published", move || {
        assert!(!published, "a failed final check must end the attempt");
        published = true;
        powershell(
            &path,
            r#"
            $acl = Get-Acl -LiteralPath $path
            $acl.SetSecurityDescriptorSddlForm("D:P(A;;FA;;;$user)(A;;FR;;;BU)", [System.Security.AccessControl.AccessControlSections]::Access)
            Set-Acl -LiteralPath $path -AclObject $acl
        "#,
        );
        Ok(())
    });
    let result = start(profile.path());
    hooks::clear();
    let Err(error) = result else {
        panic!("server admitted a published file readable by Users")
    };
    assert!(
        error
            .get_ref()
            .is_some_and(|e| e.is::<windows::TokenStorage>())
    );
}

#[test]
fn exclusive_lock_reports_a_sharing_error_without_rotating_the_private_token() {
    let profile = tempfile::tempdir().unwrap();
    let path = path(profile.path());
    let token = ensure(profile.path()).unwrap();
    let original = fs::read(&path).unwrap();
    let held = File::options()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    // A failed rename could also leave the bytes intact. The read itself must return the error.
    assert!(matches!(read(&path), Err(e) if e.raw_os_error() == Some(32)));
    assert!(matches!(ensure(profile.path()), Err(e) if e.raw_os_error() == Some(32)));
    drop(held);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(ensure(profile.path()).unwrap(), token);
}
