//! Whole-project transfers across real services, with a controlling terminal as in tty_pty.
mod common;
use common::Home;

#[test]
fn transfers_are_person_only() {
    let home = Home::new();
    for args in [
        vec!["unlock", "--recreate"],
        vec!["secret", "export", "x"],
        vec!["secret", "import-archive", "x"],
    ] {
        let out = home.hostler().args(args).output().unwrap();
        assert!(!out.status.success());
        assert!(common::stderr(&out).contains("needs a person at a terminal"));
    }
}

#[cfg(unix)]
mod tty {
    use super::*;
    use hostler::contract::secrets::{Materialize, Unlock};
    use hostler::contract::wire::Request;
    use hostler::secrets::value::{RawCommand, SecretValue};
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    const MASTER: &str = "master-canary-aa";
    const ARCHIVE: &str = "archive-canary-bb";
    const NEW: &str = "recipient-canary-cc";
    const VALUE: &str = "value-canary-dd";

    fn run(
        home: &Home,
        repo: &Path,
        args: &[&str],
        steps: &[(&str, &str)],
        success: bool,
    ) -> String {
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: openpty initializes both descriptors. Only these files own them.
        let (mut master, slave) = unsafe {
            assert_eq!(
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut()
                ),
                0
            );
            libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
            (File::from_raw_fd(master), File::from_raw_fd(slave))
        };
        let mut command = home.hostler();
        command
            .current_dir(repo)
            .args(args)
            .stdin(slave.try_clone().unwrap())
            .stderr(slave)
            .stdout(Stdio::piped());
        // SAFETY: only async-signal-safe calls before exec. fd 0 is the PTY slave.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().unwrap();
        drop(command);
        let mut screen = Vec::new();
        let mut pending = steps.iter();
        let mut step = pending.next();
        let mut since = 0;
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut poll = libc::pollfd {
            fd: master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("timed out waiting for a terminal prompt");
            }
            // SAFETY: one live pollfd for the master.
            if unsafe { libc::poll(&mut poll, 1, 100) } > 0 && poll.revents & libc::POLLIN != 0 {
                let mut buf = [0; 4096];
                let Ok(n) = master.read(&mut buf) else {
                    break;
                };
                if n == 0 {
                    break;
                }
                screen.extend_from_slice(&buf[..n]);
                if let Some((prompt, answer)) = step
                    && String::from_utf8_lossy(&screen[since..]).contains(prompt)
                {
                    writeln!(master, "{answer}").unwrap();
                    since = screen.len();
                    step = pending.next();
                }
            } else if child.try_wait().unwrap().is_some() {
                break;
            }
        }
        let output = child.wait_with_output().unwrap();
        screen.extend_from_slice(&output.stdout);
        let text = String::from_utf8_lossy(&screen).into_owned();
        assert!(!text.contains("canary"));
        assert!(step.is_none(), "missing prompt: {text}");
        assert_eq!(output.status.success(), success, "{text}");
        text
    }

    fn verify(home: &Home, repo: &Path) {
        let got = home
            .materialize(Materialize {
                run_id: uuid::Uuid::new_v4().to_string(),
                project: hostler::project::current(repo).unwrap().project,
                names: vec!["KEY".into()],
                command: RawCommand::new("test".into()),
                workspace: hostler::project::display_path(repo),
            })
            .unwrap();
        assert!(got[0].value.expose() == VALUE);
    }

    #[test]
    fn export_create_import_overwrite_and_recreate() {
        let a = Home::new();
        let sender = a.make_repo("sender");
        a.unlock_new(MASTER);
        a.approve(&sender);
        a.set(&sender, "KEY", VALUE);
        // An approved project with nothing to export is left out, and alone it is refused
        // before any prompt.
        let empty = a.make_repo("empty");
        a.approve(&empty);
        let text = run(&a, &empty, &["secret", "export", "none.zip"], &[], false);
        assert!(text.contains("nothing is selected") && !text.contains("password"));
        // A mistyped master password is asked again on the same connection.
        run(
            &a,
            &sender,
            &[
                "secret",
                "export",
                "share.zip",
                "--all",
                "--key-file",
                "archive",
            ],
            &[
                ("Master password:", "mistyped"),
                ("Master password:", MASTER),
                ("Archive password:", ARCHIVE),
                ("Repeat it:", ARCHIVE),
            ],
            true,
        );
        let path = sender.join("share.zip");
        let path = path.to_str().unwrap();
        let b = Home::new();
        let recipient = b.make_repo("recipient");
        b.approve(&recipient);
        let args = [
            "secret",
            "import-archive",
            path,
            "--map",
            "sender=recipient",
        ];
        for pw in [ARCHIVE, NEW] {
            let text = run(
                &b,
                &recipient,
                &args,
                &[
                    ("Archive password:", ARCHIVE),
                    ("[y/N]", "y"),
                    ("New master password:", pw),
                    ("Repeat it:", pw),
                ],
                pw == NEW,
            );
            if pw == ARCHIVE {
                assert!(text.contains("must differ"));
                assert!(!b.paths().kdbx.exists());
            }
        }
        verify(&b, &recipient);
        b.call(Request::SecretsLock).unwrap();
        let unlock = |password: &str| {
            Request::SecretsUnlock(Unlock {
                password: SecretValue::new(password.into()),
                key_file: None,
                forget_key_file: false,
                create: false,
            })
        };
        b.call(unlock(NEW)).unwrap();
        verify(&b, &recipient);
        let c = Home::new();
        let existing = c.make_repo("recipient");
        c.unlock_new(MASTER);
        c.approve(&existing);
        c.set(&existing, "KEY", "previous-canary");
        let mut args = args.to_vec();
        args.push("--overwrite");
        assert!(
            run(
                &c,
                &existing,
                &args,
                &[
                    ("Archive password:", ARCHIVE),
                    ("[y/N]", "yes"),
                    ("Master password:", MASTER)
                ],
                true
            )
            .contains("replaced 1")
        );
        verify(&c, &existing);
        let args = ["unlock", "--recreate"];
        run(&c, &existing, &args, &[("to continue:", "no")], false);
        verify(&c, &existing);
        let text = run(
            &c,
            &existing,
            &args,
            &[
                ("to continue:", "recreate"),
                ("New master password:", NEW),
                ("Repeat it:", NEW),
            ],
            true,
        );
        assert!(text.contains("Replaced. The old database is kept as hostler.kdbx.replaced-"));
        for home in [&a, &b, &c] {
            for file in std::fs::read_dir(home.paths().log_dir).unwrap().flatten() {
                assert!(
                    !std::fs::read_to_string(file.path())
                        .unwrap()
                        .contains("canary")
                );
            }
        }
    }
}
