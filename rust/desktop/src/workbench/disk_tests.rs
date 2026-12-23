use super::*;
use std::fs;
use tempfile::TempDir;

#[test]
fn publication_rechecks_the_source_and_does_not_clean_up_someone_elses_file() {
    for race in ["source", "stage", "replacement", "directory"] {
        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap().join("project");
        fs::create_dir(&root).unwrap();
        let path = Path::new("original");
        fs::write(root.join(path), "unchanged").unwrap();
        let (dir, location) = folder(&root, Path::new("")).unwrap();
        let mut file = access(&dir, path.as_os_str(), OFlags::RDWR).unwrap();
        let before = read(&mut file, location).unwrap();
        let mut stage = Stage::create(&dir).unwrap();
        stage.file.write_all(b"staged").unwrap();
        let staged = read(&mut stage.file, location).unwrap();
        let slot = root.join(&stage.name);
        match race {
            "source" => fs::write(root.join(path), "concurrent").unwrap(),
            "stage" => fs::write(&slot, "different").unwrap(),
            "replacement" => {
                fs::remove_file(&slot).unwrap();
                fs::write(&slot, "other process").unwrap();
            }
            _ => {
                fs::rename(&root, temp.path().join("moved")).unwrap();
                fs::create_dir(&root).unwrap();
                fs::write(root.join(path), "unrelated").unwrap();
            }
        }
        assert!(
            stage
                .publish(&root, path, &before, &mut file, &staged)
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(root.join(path)).unwrap(),
            match race {
                "source" => "concurrent",
                "directory" => "unrelated",
                _ => "unchanged",
            }
        );
        if race == "replacement" {
            assert_eq!(fs::read_to_string(&slot).unwrap(), "other process");
        } else {
            assert!(!slot.exists());
        }
    }
}
