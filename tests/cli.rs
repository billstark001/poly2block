use std::{fs, process::Command};
#[test]
fn convert_with_spatial_rules() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    fs::write(p.join("mesh.obj"), "v 0 0 0\nv 2 0 0\nv 0 0 2\nf 1 2 3\n").unwrap();
    fs::write(
        p.join("rules.json"),
        r#"{"allow":["bricks"],"regions":[{"min":[-1,3,1],"max":[-1,3,1],"allow":["stone"]}]}"#,
    )
    .unwrap();
    let res = Command::new(env!("CARGO_BIN_EXE_poly2block"))
        .current_dir(p)
        .args([
            "convert",
            "mesh.obj",
            "out.p2b",
            "--offset",
            "-1",
            "3",
            "1",
            "--rules",
            "rules.json",
        ])
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "{:?}",
        String::from_utf8_lossy(&res.stderr)
    );
    let file = fs::read(p.join("out.p2b")).unwrap();
    let (header, data) = file.split_at(file.iter().position(|&b| b == 10).unwrap());
    let json: serde_json::Value = serde_json::from_slice(header).unwrap();
    assert_eq!(json["count"], 3);
    assert_eq!(json["blocks"][0]["name"], "stone");
    assert_eq!(json["blocks"][1]["name"], "bricks");
    assert_eq!(data.len(), 1 + 3 * 18);
    assert_eq!(&data[17..19], &[1, 0]);
    assert_eq!(&data[35..37], &[2, 0]);
}
