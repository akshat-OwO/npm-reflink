use std::{fs, io::Write as _, path::Path};

use flate2::{Compression, write::GzEncoder};
use npm_reflink_core::{
    cacache::content_path,
    store::{Integrity, Store},
};
use sha2::{Digest as _, Sha512};

use super::Sandbox;

#[cfg(unix)]
fn make_writable(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    if let Ok(meta) = fs::symlink_metadata(path) {
        let mode = meta.permissions().mode();
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o700));
    }
}

#[cfg(not(unix))]
fn make_writable(_path: &Path) {}

fn put_tarball(cacache: &Path, name: &str, version: &str, body: &str) -> Integrity {
    let pkg_json = format!(r#"{{"name":"{name}","version":"{version}"}}"#);
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        for (rel, data) in [
            ("package/package.json", pkg_json.as_bytes()),
            ("package/index.js", body.as_bytes()),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, rel, data).unwrap();
        }
        builder.finish().unwrap();
    }
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&tar_bytes).unwrap();
    let bytes = gz.finish().unwrap();
    let digest: [u8; 64] = Sha512::digest(&bytes).into();
    let integrity = Integrity::from_sha512_bytes(digest);
    let path = content_path(cacache, &integrity);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
    integrity
}

#[test]
fn verify_repair_and_json_cover_damage_and_doctor_points_to_verify() {
    let sb = Sandbox::new();
    let store_dir = sb.home.join("store");
    let cache_dir = sb.home.join("cache");
    let vars = [
        ("NPM_REFLINK_DIR", store_dir.as_path()),
        ("npm_config_cache", cache_dir.as_path()),
    ];

    let empty = sb.ok(&["verify"], &vars);
    assert!(empty.contains("Checked 0 entries"), "{empty}");

    let store = Store::new(&store_dir);
    let integrity = put_tarball(&cache_dir.join("_cacache"), "demo", "1.2.3", "good\n");
    let entry = store
        .ingest_with(&integrity, |dst| {
            fs::create_dir_all(dst)?;
            fs::write(
                dst.join("package.json"),
                r#"{"name":"demo","version":"1.2.3"}"#,
            )?;
            fs::write(dst.join("index.js"), "good\n")
        })
        .unwrap();
    let file = entry.path().join("index.js");
    let mtime = fs::metadata(&file).unwrap().modified().unwrap();
    make_writable(entry.path());
    let _ = fs::remove_file(&file);
    fs::write(&file, "bad!\n").unwrap();
    fs::File::open(&file).unwrap().set_modified(mtime).unwrap();

    let out = sb.run(&["verify"], &vars);
    assert!(!out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("demo@1.2.3"), "{text}");
    assert!(text.contains("need a reinstall"), "{text}");

    let json_out = sb.run(&["verify", "--json"], &vars);
    assert!(!json_out.status.success(), "{json_out:?}");
    let parsed: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(parsed["damaged"], 1);
    assert_eq!(parsed["entries"][0]["status"], "damaged");
    assert_eq!(parsed["entries"][0]["package"], "demo@1.2.3");

    let repair_out = sb.run(&["verify", "--repair"], &vars);
    assert!(!repair_out.status.success(), "{repair_out:?}");
    let repair_text = String::from_utf8(repair_out.stdout).unwrap();
    assert!(
        repair_text.contains("rebuilt from npm cache"),
        "{repair_text}"
    );
    assert!(repair_text.contains("need a reinstall"), "{repair_text}");
    assert_eq!(fs::read_to_string(&file).unwrap(), "good\n");

    let status = sb.ok(&["status"], &vars);
    assert!(status.contains("Repairs:  1 (last: demo@1.2.3"), "{status}");

    let clean = sb.ok(&["verify"], &vars);
    assert!(
        clean.contains("1 checked, 1 verified, 0 damaged."),
        "{clean}"
    );

    let doctor = sb.ok(&["doctor"], &vars);
    assert!(doctor.contains("npm-reflink verify"), "{doctor}");

    make_writable(entry.path());
}
