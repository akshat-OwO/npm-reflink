use std::{
    ffi::OsStr,
    io,
    path::Path,
    process::{Command, Stdio},
};

pub(crate) fn detached_command(name: &str, store_root: &Path) -> io::Result<Command> {
    let store_root = std::path::absolute(store_root)?;
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args([OsStr::new(name), OsStr::new("--store-dir")])
        .arg(&store_root)
        .current_dir(&store_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    Ok(cmd)
}
