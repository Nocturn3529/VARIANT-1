use variant1_workbench_files::is_windows_project_path;

pub(super) fn folder(path: &str) -> bool {
    path.as_bytes().get(1) == Some(&b':') && is_windows_project_path(path)
}

pub(super) fn relative(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && !path.ends_with('/')
        && folder(&format!("C:/{path}"))
        && path.split('/').all(|piece| {
            !piece.eq_ignore_ascii_case(".git") && !piece.eq_ignore_ascii_case("git~1")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_paths_stay_on_the_selected_drive() {
        for value in ["work/Notes Δ.txt", "a b/-file", "資料/日", "file.name"] {
            assert!(relative(value), "{value}");
        }
        for value in [
            "",
            "/",
            "C:/file",
            "a:b",
            "x/../a",
            "a//b",
            "a/",
            r"a\b",
            r"\\host\file",
            ".Git/x",
            "a/git~1/config",
            "src/nUl.txt",
            "bad./a",
            "a/b ",
            "x/\u{202e}y",
        ] {
            assert!(!relative(value), "{value}");
        }
        for value in ["C:/Work tree", r"D:\Repo\.git", "X:/"] {
            assert!(folder(value));
        }
        for value in [
            r"\\server\repo",
            r"\\?\C:\repo",
            "C:repo",
            "/tmp",
            "C:/../a",
        ] {
            assert!(!folder(value), "{value}");
        }
    }
}
