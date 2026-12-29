//! Command-line parsing and single-instance IPC payload serialization.

use crate::address::parse_address;
use crate::model::Location;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchRequest {
    pub new_window: bool,
    pub location: Location,
    pub select_item: Option<String>,
}

/// Returns true if `--self-test` was passed on the command line.
pub fn is_self_test<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().skip(1).any(|a| a.as_ref() == "--self-test")
}

/// Parses `kimpor-explorer.exe [--new-window] [--select <path>] [<folder path | shell: name | ::{CLSID}>]`.
pub fn parse_args<I, S>(args: I) -> LaunchRequest
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut new_window = false;
    let mut select_path: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut iter = args.into_iter().skip(1); // skip argv[0]

    while let Some(arg) = iter.next() {
        let s = arg.as_ref();
        match s {
            "--new-window" | "/n" => new_window = true,
            "--select" | "/select" => {
                if let Some(p) = iter.next() {
                    select_path = Some(p.as_ref().to_string());
                }
            }
            _ if s.starts_with("--select=") => {
                select_path = Some(s["--select=".len()..].to_string());
            }
            _ if s.starts_with("/select,") => {
                select_path = Some(s["/select,".len()..].to_string());
            }
            _ if !s.starts_with('-') => {
                positional.push(s.to_string());
            }
            _ => {}
        }
    }

    let target = if positional.is_empty() {
        None
    } else {
        Some(positional.join(" "))
    };

    if let Some(sel) = select_path {
        let trimmed = sel.trim().trim_matches('"');
        let p = PathBuf::from(trimmed);
        let item_name = p.file_name().map(|n| n.to_string_lossy().into_owned());
        let parent = p
            .parent()
            .filter(|par| !par.as_os_str().is_empty())
            .map(|par| Location::Path(par.to_path_buf()))
            .unwrap_or(Location::ThisPc);
        return LaunchRequest {
            new_window,
            location: parent,
            select_item: item_name,
        };
    }

    let location = match target {
        Some(t) if !t.trim().is_empty() => parse_address(&t, None),
        _ => Location::Home,
    };

    LaunchRequest {
        new_window,
        location,
        select_item: None,
    }
}

/// Encodes a launch request for `WM_COPYDATA` handoff to an existing window.
pub fn encode_ipc(req: &LaunchRequest) -> String {
    let kind = match &req.location {
        Location::Home => "home",
        Location::ThisPc => "thispc",
        Location::RecycleBin => "recycle",
        Location::Network => "network",
        Location::Path(_) => "path",
        Location::Shell { .. } => "shell",
    };
    let val = match &req.location {
        Location::Path(p) => p.to_string_lossy().into_owned(),
        Location::Shell { parsing_name, .. } => parsing_name.clone(),
        _ => String::new(),
    };
    let sel = req.select_item.as_deref().unwrap_or("");
    format!("{kind}\t{val}\t{sel}")
}

/// Decodes a `WM_COPYDATA` handoff payload.
pub fn decode_ipc(payload: &str) -> Option<LaunchRequest> {
    let mut parts = payload.splitn(3, '\t');
    let kind = parts.next()?;
    let val = parts.next().unwrap_or("");
    let sel = parts.next().unwrap_or("");
    let location = match kind {
        "home" => Location::Home,
        "thispc" => Location::ThisPc,
        "recycle" => Location::RecycleBin,
        "network" => Location::Network,
        "path" => Location::Path(PathBuf::from(val)),
        "shell" => Location::Shell {
            display_name: val.rsplit('\\').next().unwrap_or(val).to_string(),
            parsing_name: val.to_string(),
        },
        _ => return None,
    };
    Some(LaunchRequest {
        new_window: false,
        location,
        select_item: if sel.is_empty() { None } else { Some(sel.to_string()) },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_test_flag_detected() {
        assert!(is_self_test(["kimpor-explorer.exe", "--self-test"]));
        assert!(is_self_test(["kimpor-explorer.exe", "--new-window", "--self-test"]));
        assert!(!is_self_test(["kimpor-explorer.exe"]));
        assert!(!is_self_test(["kimpor-explorer.exe", r"C:\Temp"]));
    }

    #[test]
    fn no_args_opens_home() {
        let req = parse_args(["kimpor-explorer.exe"]);
        assert!(!req.new_window);
        assert_eq!(req.location, Location::Home);
        assert_eq!(req.select_item, None);
    }

    #[test]
    fn select_opens_parent_with_item_selected() {
        let req = parse_args(["kimpor-explorer.exe", "--select", r"C:\Temp\report.pdf"]);
        assert_eq!(req.location, Location::Path(PathBuf::from(r"C:\Temp")));
        assert_eq!(req.select_item.as_deref(), Some("report.pdf"));
    }

    #[test]
    fn new_window_and_shell_target() {
        let req = parse_args(["kimpor-explorer.exe", "--new-window", "::{645FF040-5081-101B-9F08-00AA002F954E}"]);
        assert!(req.new_window);
        assert_eq!(req.location, Location::RecycleBin);
    }

    #[test]
    fn drive_root_from_the_folder_handler() {
        // `"%1"` with `C:\` reaches the program as `C:"`, the backslash having escaped the quote.
        let req = parse_args(["kimpors-dock.exe", "C:\""]);
        assert_eq!(req.location, Location::Path(PathBuf::from(r"C:\")));
    }

    #[test]
    fn ipc_round_trip() {
        let orig = LaunchRequest {
            new_window: false,
            location: Location::Path(PathBuf::from(r"C:\Users\Test\ឯកសារ")),
            select_item: Some("សួស្តី.txt".to_string()),
        };
        let encoded = encode_ipc(&orig);
        let decoded = decode_ipc(&encoded).unwrap();
        assert_eq!(decoded, orig);
    }
}
