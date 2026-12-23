pub(super) fn valid(path: &str) -> bool {
    local(path, cfg!(windows))
}

fn component(part: &str) -> bool {
    !part.is_empty()
        && part.trim() == part
        && !matches!(part, "." | "..")
        && !part.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
}

fn local(path: &str, windows: bool) -> bool {
    if path.chars().count() > 32768 {
        return false;
    }
    if windows {
        path.as_bytes().get(1) == Some(&b':')
            && variant1_workbench_files::is_windows_project_path(path)
            && path[3..].split(['/', '\\']).all(component)
    } else {
        path.strip_prefix('/')
            .is_some_and(|tail| tail.split('/').all(component))
    }
}

pub(super) fn matches(raw: &str, saved: &str) -> bool {
    equivalent(raw, saved, cfg!(windows), cfg!(target_os = "macos"))
}

fn equivalent(raw: &str, saved: &str, windows: bool, mac: bool) -> bool {
    if !local(raw, windows) {
        return false;
    }
    if saved == raw {
        return true;
    }
    if windows {
        return local(saved, true)
            && raw.as_bytes()[0].eq_ignore_ascii_case(&saved.as_bytes()[0])
            && raw[1..].replace('/', "\\") == saved[1..].replace('/', "\\");
    }
    mac && ["/tmp/", "/var/", "/etc/"]
        .iter()
        .any(|root| raw.starts_with(root))
        && saved.strip_prefix("/private") == Some(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_full_unambiguous_paths_are_reviewable() {
        for name in [
            "",
            " ",
            " file",
            "file ",
            ".",
            "..",
            "./a",
            "a/./b",
            "a/../b",
            "file/",
            "file/.",
            "/x",
            "a//b",
            "a\nb",
            "\t",
            "a\u{202a}b",
            "\u{061c}",
            "x\u{2060}",
            "\u{feff}",
            "a\u{200c}b",
            "a\u{ad}b",
        ] {
            assert!(!local(&format!("/new/{name}"), false));
            assert!(!local(&format!("D:/new/{name}"), true));
        }
        assert!(local("/home/Notes and views/東京.md", false));
        assert!(!local("note.md", false));
        assert!(!local("//server/share", false));
        assert!(!local(&format!("/{}", "a".repeat(32768)), false));
        for path in [
            r"\\net\share\x",
            r"\\?\C:\out.md",
            r"C:\",
            r"C:file",
            "1:/out",
            "C:/a:b",
            "C:/nul.txt",
            "C:/a.",
            "C://x",
            r"C:\a\\B",
        ] {
            assert!(!local(path, true));
        }
    }

    #[test]
    fn receipt_allows_only_platform_spellings_of_the_approved_name() {
        for name in ["/tmp/x", "/var/run/x", "/etc/x"] {
            let saved = format!("/private{name}");
            assert!(equivalent(name, &saved, false, true));
            assert!(!equivalent(name, &saved, false, false));
            assert!(!equivalent(&saved, name, false, true));
        }
        assert!(!equivalent("/tmp1/foo", "/private/tmp1/foo", false, true));
        assert!(equivalent(
            "c:/Notes/東京.md",
            r"C:\Notes\東京.md",
            true,
            false
        ));
        for other in [
            r"C:\notes\a",
            r"c:\Notes\A",
            "c:/Notes//a",
            "d:/Notes/a",
            r"\\?\C:\Notes\a",
        ] {
            assert!(!equivalent("c:/Notes/a", other, true, false));
        }
    }
}
