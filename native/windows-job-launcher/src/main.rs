#![cfg_attr(windows, windows_subsystem = "windows")]

use std::ffi::OsString;
use std::io;

#[cfg(windows)]
mod windows;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    #[cfg_attr(not(windows), allow(dead_code))]
    WindowsJob {
        control_pipe: OsString,
        hide: bool,
        memory_limit_bytes: Option<u64>,
        below_normal_priority: bool,
        command_args: Vec<OsString>,
    },
}

fn parse_positive_u64(value: &OsString, flag: &str) -> io::Result<u64> {
    let text = value.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{flag} value must be UTF-8"),
        )
    })?;
    let parsed = text.parse::<u64>().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{flag} must be a positive integer"),
        )
    })?;
    if parsed == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{flag} must be greater than zero"),
        ));
    }
    Ok(parsed)
}

fn parse_optional_flags(
    arguments: &[OsString],
    start_index: usize,
) -> io::Result<(Option<u64>, bool, usize)> {
    let mut index = start_index;
    let mut memory_limit_bytes = None;
    let mut below_normal_priority = false;
    while index < arguments.len() {
        if arguments[index] == "--" {
            return Ok((memory_limit_bytes, below_normal_priority, index));
        }
        if arguments[index] == "--memory-limit-bytes" {
            let value = arguments.get(index + 1).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--memory-limit-bytes requires a value",
                )
            })?;
            memory_limit_bytes = Some(parse_positive_u64(value, "--memory-limit-bytes")?);
            index += 2;
            continue;
        }
        if arguments[index] == "--below-normal-priority" {
            below_normal_priority = true;
            index += 1;
            continue;
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unexpected launcher option before --",
        ));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "missing -- command separator",
    ))
}

pub(crate) fn parse_mode(arguments: &[OsString]) -> io::Result<Mode> {
    if arguments.len() < 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected CONTROL HIDE [--memory-limit-bytes BYTES] [--below-normal-priority] -- COMMAND [ARGS]",
        ));
    }
    let (memory_limit_bytes, below_normal_priority, separator_index) =
        parse_optional_flags(arguments, 2)?;
    let command_args = arguments[separator_index + 1..].to_vec();
    if command_args.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected COMMAND after --",
        ));
    }
    Ok(Mode::WindowsJob {
        control_pipe: arguments[0].clone(),
        hide: arguments[1] == "1",
        memory_limit_bytes,
        below_normal_priority,
        command_args,
    })
}

#[cfg(any(windows, test))]
pub(crate) fn quote_argument(argument: &[u16], output: &mut Vec<u16>) {
    output.push(b'"' as u16);
    let mut slashes = 0;
    for &character in argument {
        if character == b'\\' as u16 {
            slashes += 1;
            continue;
        }
        if character == b'"' as u16 {
            output.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2 + 1));
        } else {
            output.extend(std::iter::repeat_n(b'\\' as u16, slashes));
        }
        slashes = 0;
        output.push(character);
    }
    output.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
    output.push(b'"' as u16);
}

/// Parses a Windows command line following Win32 `CommandLineToArgvW` rules.
#[cfg(test)]
pub(crate) fn parse_windows_command_line(command_line: &str) -> Vec<String> {
    let chars: Vec<char> = command_line.chars().collect();
    let len = chars.len();
    let mut index = 0;
    let mut args = Vec::new();

    while index < len && (chars[index] == ' ' || chars[index] == '\t') {
        index += 1;
    }
    if index >= len {
        return args;
    }

    // argv[0] uses simpler quoting rules (no backslash escaping).
    let mut argv0 = String::new();
    let mut in_quotes = false;
    while index < len {
        let ch = chars[index];
        if ch == '"' {
            in_quotes = !in_quotes;
        } else if !in_quotes && (ch == ' ' || ch == '\t') {
            break;
        } else {
            argv0.push(ch);
        }
        index += 1;
    }
    args.push(argv0);

    loop {
        while index < len && (chars[index] == ' ' || chars[index] == '\t') {
            index += 1;
        }
        if index >= len {
            break;
        }
        let mut arg = String::new();
        let mut quoted = false;
        while index < len {
            let mut slashes = 0;
            while index < len && chars[index] == '\\' {
                slashes += 1;
                index += 1;
            }
            if index < len && chars[index] == '"' {
                for _ in 0..(slashes / 2) {
                    arg.push('\\');
                }
                if slashes % 2 == 1 {
                    arg.push('"');
                    index += 1;
                } else {
                    index += 1;
                    if quoted && index < len && chars[index] == '"' {
                        // Doubled quote inside quoted section emits a literal quote.
                        arg.push('"');
                        index += 1;
                    } else {
                        quoted = !quoted;
                    }
                }
                continue;
            }
            for _ in 0..slashes {
                arg.push('\\');
            }
            if index >= len {
                break;
            }
            let ch = chars[index];
            if !quoted && (ch == ' ' || ch == '\t') {
                break;
            }
            arg.push(ch);
            index += 1;
        }
        args.push(arg);
    }

    args
}

fn run_main() -> io::Result<i32> {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let Mode::WindowsJob {
        control_pipe,
        hide,
        memory_limit_bytes,
        below_normal_priority,
        command_args,
    } = parse_mode(&arguments)?;
    #[cfg(windows)]
    {
        windows::run_job_mode(
            &control_pipe,
            hide,
            memory_limit_bytes,
            below_normal_priority,
            &command_args,
        )
        .map(|code| code as i32)
    }
    #[cfg(not(windows))]
    {
        let _ = (
            control_pipe,
            hide,
            memory_limit_bytes,
            below_normal_priority,
            command_args,
        );
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows Job Objects require Windows",
        ))
    }
}

fn main() {
    match run_main() {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("Process supervisor failed: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn preserves_empty_quotes_spaces_and_trailing_backslashes() {
        for (input, expected) in [
            ("", "\"\""),
            ("a b", "\"a b\""),
            ("a\"b", "\"a\\\"b\""),
            ("a\\", "\"a\\\\\""),
            ("a\\\"b", "\"a\\\\\\\"b\""),
        ] {
            let mut actual = Vec::new();
            quote_argument(&input.encode_utf16().collect::<Vec<_>>(), &mut actual);
            assert_eq!(String::from_utf16(&actual).unwrap(), expected);
        }
    }

    #[test]
    fn parses_windows_command_lines_with_quotes_spaces_and_backslashes() {
        assert_eq!(
            parse_windows_command_line(
                r#""C:\Program Files\EVB\evb-scan-cleanup.exe" --manifest "C:\temp\my dir\manifest.json" "a\"b" "c\\""#
            ),
            vec![
                r"C:\Program Files\EVB\evb-scan-cleanup.exe",
                "--manifest",
                r"C:\temp\my dir\manifest.json",
                r#"a"b"#,
                r"c\",
            ]
        );
        assert_eq!(parse_windows_command_line("   "), Vec::<String>::new());
    }

    #[test]
    fn parses_windows_job_mode() {
        assert_eq!(
            parse_mode(&os(&[
                r"\\.\pipe\test",
                "1",
                "--memory-limit-bytes",
                "4294967296",
                "--",
                "pdftoppm.exe",
                "in.pdf",
            ]))
            .unwrap(),
            Mode::WindowsJob {
                control_pipe: OsString::from(r"\\.\pipe\test"),
                hide: true,
                memory_limit_bytes: Some(4_294_967_296),
                below_normal_priority: false,
                command_args: os(&["pdftoppm.exe", "in.pdf"]),
            }
        );
        assert!(parse_mode(&os(&[
            r"\\.\pipe\test",
            "1",
            "--memory-limit-bytes",
            "0",
            "--",
            "pdftoppm.exe",
        ]))
        .is_err());
    }

    #[test]
    fn parses_below_normal_priority_flag_in_windows_mode() {
        assert_eq!(
            parse_mode(&os(&[
                r"\\.\pipe\test",
                "1",
                "--memory-limit-bytes",
                "1073741824",
                "--below-normal-priority",
                "--",
                "evb-engine.exe",
                "view",
            ]))
            .unwrap(),
            Mode::WindowsJob {
                control_pipe: OsString::from(r"\\.\pipe\test"),
                hide: true,
                memory_limit_bytes: Some(1_073_741_824),
                below_normal_priority: true,
                command_args: os(&["evb-engine.exe", "view"]),
            }
        );
    }
}
