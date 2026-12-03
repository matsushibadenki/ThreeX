use std::{fs, path::PathBuf, process::Command, sync::Arc};
use threex_core::{Document, texture_mips::*};
use threex_storage::DocumentStore;

#[test]
fn cli_compares_uv_edits_and_reports_missing_generations() {
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let path = std::env::temp_dir().join(format!("threex-saved-diff-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let dir = Temp(path);
    let store = DocumentStore::new(&dir.0);
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_threex-saved-diff"))
            .arg(&dir.0)
            .args(args)
            .output()
            .unwrap()
    };
    let read = |args: &[&str]| -> serde_json::Value {
        let output = run(args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };
    assert!(read(&[]).is_null());

    let make_scene = |n: u8| {
        let coarse = vec![n, 0, 0, 255];
        let vertex = TexturedVertex {
            position: [0.; 3],
            uv: [0., f32::from(n)],
        };
        TextureScene {
            materials: vec![Arc::new(TextureMaterial {
                source: [n; 32],
                layout: MipLayout::new(
                    [1, 1],
                    &[MipDescriptor {
                        offset: 0,
                        hash: threex_core::asset_pages::page_hash(&coarse),
                    }],
                    4,
                )
                .unwrap(),
                coarse,
            })],
            meshes: vec![Arc::new(TexturedMesh {
                material: 0,
                vertices: [vertex; 3].into(),
                indices: [0, 1, 2].into(),
            })],
        }
    };
    let mut doc = Document::default();
    doc.set_textures(make_scene(0)).unwrap();
    store.save(&doc).unwrap();
    assert!(read(&[]).is_null());
    doc.set_textures(make_scene(1)).unwrap();
    store.save(&doc).unwrap();
    let report = read(&[]);
    assert_eq!(report["from_generation"], "1");
    assert_eq!(report["to_generation"], "2");
    assert_eq!(report["meshes"]["modified"], 1);
    assert_eq!(report["materials"]["modified"], 1);
    assert!(report["details"].as_array().unwrap().is_empty());
    assert_eq!(read(&["2", "1"])["from_revision"], "2");
    assert!(!run(&["1", "3"]).status.success());
}
