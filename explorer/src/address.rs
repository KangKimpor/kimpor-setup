//! Address bar text parsing and breadcrumb segment construction.
//! Fixes #27: `shell:Desktop`, `shell:Documents`, `shell:Pictures`, etc. resolve via
//! `SHGetKnownFolderPath` (`KnownFolders::resolve()`) so redirected folders (e.g. `D:\Pictures`
//! or OneDrive) work accurately.

use crate::fs_enum::KnownFolders;
use crate::model::{strip_verbatim_prefix, Location};
use std::path::{Path, PathBuf};

/// One clickable breadcrumb segment in the address bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Breadcrumb {
    pub label: String,
    pub location: Location,
}

/// Parses user-entered address text (paths, `\\?\`, UNC, `shell:...`, `::{CLSID}`, `%ENV%`,
/// special folder names, or relative paths) into a `Location`.
pub fn parse_address(raw: &str, current: Option<&Location>) -> Location {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Location::Home;
    }

    let expanded = expand_env_vars(trimmed);
    let lower = expanded.to_ascii_lowercase();

    match lower.as_str() {
        "home" | "quick access" => return Location::Home,
        "this pc" | "computer" | "my computer" | "::{20d04fe0-3aea-1069-a2d8-08002b30309d}"
        | "shell:mycomputerfolder" => return Location::ThisPc,
        "recycle bin" | "::{645ff040-5081-101b-9f08-00aa002f954e}" | "shell:recyclebinfolder" => {
            return Location::RecycleBin;
        }
        "network" | "::{f02c1a0d-be21-4350-88b0-7367fc96ef3c}" | "shell:networkplacesfolder" => {
            return Location::Network;
        }
        _ => {}
    }

    // Known `shell:` aliases and CLSIDs
    if lower.starts_with("shell:") || lower.starts_with("::{") {
        if let Some(resolved) = resolve_known_shell_alias(&lower) {
            return resolved;
        }
        return Location::Shell {
            display_name: expanded.clone(),
            parsing_name: expanded,
        };
    }

    // Bare drive letter like `C:` -> `C:\`
    let normalized = if expanded.len() == 2
        && expanded.as_bytes()[0].is_ascii_alphabetic()
        && expanded.as_bytes()[1] == b':'
    {
        format!("{}\\", expanded.to_ascii_uppercase())
    } else {
        expanded.replace('/', "\\")
    };

    // Absolute Windows path, UNC path, or verbatim path
    let is_abs = normalized.starts_with(r"\\")
        || (normalized.len() >= 3
            && normalized.as_bytes()[0].is_ascii_alphabetic()
            && normalized.as_bytes()[1] == b':'
            && normalized.as_bytes()[2] == b'\\');

    let full = if is_abs {
        PathBuf::from(&normalized)
    } else if let Some(Location::Path(base)) = current {
        normalize_dot_segments(&base.join(&normalized))
    } else {
        PathBuf::from(&normalized)
    };

    // Check if path points inside or directly to a `.zip` archive container
    let full_str = full.to_string_lossy();
    if is_zip_container_path(&full_str) {
        let name = full
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| full_str.to_string());
        return Location::Shell {
            display_name: name,
            parsing_name: full_str.into_owned(),
        };
    }

    Location::Path(full)
}

fn is_zip_container_path(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.ends_with(".zip") || lower.contains(".zip\\")
}

/// Resolves `shell:...` aliases using the OS Known Folders (`SHGetKnownFolderPath`), honoring
/// redirected Desktop / Downloads / Documents / Pictures / Music / Videos folders (fixes #27).
fn resolve_known_shell_alias(lower: &str) -> Option<Location> {
    let kf = KnownFolders::resolve();
    let profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    let path = match lower {
        "shell:desktop" => kf.desktop.or_else(|| profile.map(|p| p.join("Desktop"))),
        "shell:downloads" => kf.downloads.or_else(|| profile.map(|p| p.join("Downloads"))),
        "shell:personal" | "shell:documents" => kf.documents.or_else(|| profile.map(|p| p.join("Documents"))),
        "shell:my pictures" | "shell:pictures" => kf.pictures.or_else(|| profile.map(|p| p.join("Pictures"))),
        "shell:my music" | "shell:music" => kf.music.or_else(|| profile.map(|p| p.join("Music"))),
        "shell:my video" | "shell:videos" => kf.videos.or_else(|| profile.map(|p| p.join("Videos"))),
        "shell:recent" => kf.recent,
        "shell:profile" => profile,
        _ => None,
    }?;
    Some(Location::Path(path))
}

/// Expands `%VAR%` environment variables in an address string.
pub fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var = &after[..end];
            if !var.is_empty() {
                if let Ok(val) = std::env::var(var) {
                    out.push_str(&val);
                } else {
                    out.push('%');
                    out.push_str(var);
                    out.push('%');
                }
            }
            rest = &after[end + 1..];
        } else {
            out.push('%');
            rest = after;
            break;
        }
    }
    out.push_str(rest);
    out
}

fn normalize_dot_segments(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Builds Windows 11-style clickable breadcrumbs for any location.
pub fn build_breadcrumbs(loc: &Location) -> Vec<Breadcrumb> {
    match loc {
        Location::Home => vec![Breadcrumb {
            label: "Home".to_string(),
            location: Location::Home,
        }],
        Location::ThisPc => vec![Breadcrumb {
            label: "This PC".to_string(),
            location: Location::ThisPc,
        }],
        Location::RecycleBin => vec![Breadcrumb {
            label: "Recycle Bin".to_string(),
            location: Location::RecycleBin,
        }],
        Location::Network => vec![Breadcrumb {
            label: "Network".to_string(),
            location: Location::Network,
        }],
        Location::Path(p) => {
            let clean = strip_verbatim_prefix(p);
            let mut crumbs = Vec::new();
            if clean.starts_with(r"\\") {
                crumbs.push(Breadcrumb {
                    label: "Network".to_string(),
                    location: Location::Network,
                });
                let trimmed = clean.trim_start_matches('\\');
                let parts: Vec<&str> = trimmed.split('\\').filter(|s| !s.is_empty()).collect();
                if parts.len() >= 2 {
                    let mut acc = format!(r"\\{}\{}", parts[0], parts[1]);
                    crumbs.push(Breadcrumb {
                        label: format!(r"\\{}\{}", parts[0], parts[1]),
                        location: Location::Path(PathBuf::from(&acc)),
                    });
                    for seg in &parts[2..] {
                        acc.push('\\');
                        acc.push_str(seg);
                        crumbs.push(Breadcrumb {
                            label: (*seg).to_string(),
                            location: Location::Path(PathBuf::from(&acc)),
                        });
                    }
                } else if parts.len() == 1 {
                    crumbs.push(Breadcrumb {
                        label: format!(r"\\{}", parts[0]),
                        location: Location::Path(PathBuf::from(&clean)),
                    });
                }
                return crumbs;
            }

            crumbs.push(Breadcrumb {
                label: "This PC".to_string(),
                location: Location::ThisPc,
            });
            let mut acc = PathBuf::new();
            let parts: Vec<&str> = clean.split('\\').filter(|s| !s.is_empty()).collect();
            for (i, seg) in parts.iter().enumerate() {
                if i == 0 && seg.ends_with(':') {
                    acc.push(format!("{seg}\\"));
                    crumbs.push(Breadcrumb {
                        label: format!("Local Disk ({seg})"),
                        location: Location::Path(acc.clone()),
                    });
                } else {
                    acc.push(seg);
                    crumbs.push(Breadcrumb {
                        label: (*seg).to_string(),
                        location: Location::Path(acc.clone()),
                    });
                }
            }
            crumbs
        }
        Location::Shell { display_name, parsing_name } => {
            if parsing_name.len() >= 3
                && parsing_name.as_bytes()[0].is_ascii_alphabetic()
                && parsing_name.as_bytes()[1] == b':'
            {
                let mut crumbs = vec![Breadcrumb {
                    label: "This PC".to_string(),
                    location: Location::ThisPc,
                }];
                let parts: Vec<&str> = parsing_name.split('\\').filter(|s| !s.is_empty()).collect();
                let mut acc = String::new();
                let mut inside_zip = false;
                for (i, seg) in parts.iter().enumerate() {
                    if i == 0 && seg.ends_with(':') {
                        acc = format!("{seg}\\");
                        crumbs.push(Breadcrumb {
                            label: format!("Local Disk ({seg})"),
                            location: Location::Path(PathBuf::from(&acc)),
                        });
                    } else {
                        if !acc.ends_with('\\') {
                            acc.push('\\');
                        }
                        acc.push_str(seg);
                        if seg.to_ascii_lowercase().ends_with(".zip") {
                            inside_zip = true;
                        }
                        let loc = if inside_zip {
                            Location::Shell {
                                display_name: (*seg).to_string(),
                                parsing_name: acc.clone(),
                            }
                        } else {
                            Location::Path(PathBuf::from(&acc))
                        };
                        crumbs.push(Breadcrumb {
                            label: (*seg).to_string(),
                            location: loc,
                        });
                    }
                }
                return crumbs;
            }
            vec![
                Breadcrumb {
                    label: "This PC".to_string(),
                    location: Location::ThisPc,
                },
                Breadcrumb {
                    label: if display_name.is_empty() {
                        parsing_name.clone()
                    } else {
                        display_name.clone()
                    },
                    location: loc.clone(),
                },
            ]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_special_locations_and_clsids() {
        assert_eq!(parse_address("", None), Location::Home);
        assert_eq!(parse_address("Home", None), Location::Home);
        assert_eq!(parse_address("This PC", None), Location::ThisPc);
        assert_eq!(parse_address("Recycle Bin", None), Location::RecycleBin);
        assert_eq!(
            parse_address("::{645FF040-5081-101B-9F08-00AA002F954E}", None),
            Location::RecycleBin
        );
        assert_eq!(parse_address("shell:MyComputerFolder", None), Location::ThisPc);
        assert_eq!(parse_address("Network", None), Location::Network);
    }

    #[test]
    fn regression_27_shell_aliases_match_os_known_folders() {
        let kf = KnownFolders::resolve();
        if let Some(pics) = kf.pictures {
            assert_eq!(parse_address("shell:Pictures", None), Location::Path(pics));
        }
        if let Some(docs) = kf.documents {
            assert_eq!(parse_address("shell:Documents", None), Location::Path(docs));
        }
        if let Some(desk) = kf.desktop {
            assert_eq!(parse_address("shell:Desktop", None), Location::Path(desk));
        }
    }

    #[test]
    fn parses_drive_unc_relative_and_zip() {
        assert_eq!(parse_address("c:", None), Location::Path(PathBuf::from(r"C:\")));
        assert_eq!(
            parse_address(r"\\server\share\docs", None),
            Location::Path(PathBuf::from(r"\\server\share\docs"))
        );
        let base = Location::Path(PathBuf::from(r"C:\Users\Kimpor\Docs"));
        assert_eq!(
            parse_address(r"..\Photos", Some(&base)),
            Location::Path(PathBuf::from(r"C:\Users\Kimpor\Photos"))
        );
        assert!(matches!(
            parse_address(r"C:\Temp\bundle.zip\sub", None),
            Location::Shell { .. }
        ));
    }

    #[test]
    fn builds_breadcrumbs_for_windows_and_unc_paths() {
        let crumbs = build_breadcrumbs(&Location::Path(PathBuf::from(r"C:\Users\Kimpor\ឯកសារ")));
        let labels: Vec<&str> = crumbs.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, vec!["This PC", "Local Disk (C:)", "Users", "Kimpor", "ឯកសារ"]);

        let unc = build_breadcrumbs(&Location::Path(PathBuf::from(r"\\nas\media\films")));
        let unc_labels: Vec<&str> = unc.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(unc_labels, vec!["Network", r"\\nas\media", "films"]);
    }
}
