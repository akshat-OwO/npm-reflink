use super::{tar::StrippedPath, *};

#[derive(Debug, Default)]
pub(crate) struct RootFiles {
    pub(crate) manifest: Option<Vec<u8>>,
    pub(crate) has_gyp: bool,
}

pub(crate) fn read_root_files(tarball: &[u8]) -> io::Result<RootFiles> {
    let decoder = GzipMemberReader::new(tarball);
    let guarded = GuardedReader::new(decoder, tarball.len() as u64);
    let mut found = RootFiles::default();
    for entry in Archive::new(guarded).entries()? {
        let mut entry = entry?;
        let path = normalize_and_strip_path(&entry.path_bytes(), 1);
        let Ok(StrippedPath::Relative(path)) = path else {
            continue;
        };
        match path.as_slice() {
            [name] if name == "package.json" => {
                let mut manifest = Vec::new();
                entry.read_to_end(&mut manifest)?;
                found.manifest = Some(manifest);
            }
            [name] => found.has_gyp |= name == "binding.gyp",
            _ => {}
        }
    }
    Ok(found)
}
