#[cfg(target_os = "linux")]
#[test]
fn python_and_rust_respect_the_same_job_lock() {
    use std::fs;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use threedp_rs::evidence::JobLock;

    let root = std::env::temp_dir().join(format!("3dp-rs-lock-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let mut child = Command::new("python3")
        .arg("-c")
        .arg("import fcntl,pathlib,sys,time; f=(pathlib.Path(sys.argv[1])/'.lock').open('a'); fcntl.flock(f,fcntl.LOCK_EX|fcntl.LOCK_NB); print('locked',flush=True); time.sleep(10)")
        .arg(&root)
        .stdout(Stdio::piped())
        .spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "locked\n");
    assert_eq!(
        JobLock::acquire(&root).err().unwrap().kind(),
        std::io::ErrorKind::WouldBlock
    );
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(JobLock::acquire(&root).is_ok());
    fs::remove_dir_all(root).unwrap();
}
