use super::*;

#[test]
fn the_key_secret_is_created_by_one_thread_per_store() {
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let store = Store::new(dir.path());
    let creating = secret::start_creating_secret(&store).unwrap();
    assert!(secret::start_creating_secret(&store.clone()).is_none());
    let saved_with = secret::secret_or_create(&store).unwrap();
    creating.join().unwrap();
    let kept = GitMemo::new(store.root()).secret().unwrap();
    assert_eq!(kept, Some(saved_with));
}

#[test]
fn a_half_written_key_secret_is_waited_for() {
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let store = Store::new(dir.path());
    let path = dir.path().join("v2/git/hmac-key");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, [7; 16]).unwrap();
    let writing = store.secret_creation.running.lock().unwrap();
    let read = std::thread::scope(|scope| {
        let read = scope.spawn(|| secret::secret_or_create(&store));
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(&path, [7; 32]).unwrap();
        drop(writing);
        read.join().unwrap()
    });
    assert_eq!(read.unwrap(), secret());

    fs::write(&path, [7; 16]).unwrap();
    let broken = secret::secret_or_create(&store).unwrap_err();
    assert_eq!(broken.kind(), io::ErrorKind::InvalidData);
}
