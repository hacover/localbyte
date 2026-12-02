use std::{
    fs::{File, OpenOptions},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
};

pub const MARKER: &str = "/tmp/localbyte-runner/ownership.uncertain";

// Serialize ALL integration test binaries/threads around the real production
// singleton. No alternate lock name, env override, or production bypass exists.
// This separate test-only gate never opens or changes the runner's lock inode.
pub fn serialize() -> File {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open("/tmp/localbyte-runner-tests.lock")
        .unwrap();
    assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
    file
}
