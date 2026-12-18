//! P8a H1a (P2-8): the person-only methods of contract 9 carry `person: bool`, and the service
//! refuses `person: false` itself, before anything else, with `PermissionDenied`, the standard
//! text and the command as recovery, as `devices.add|rename|remove|forget_sessions` do. Raw RPC
//! against the real binary: the CLI's terminal check is skipped, so only the service decides.
//!
//! Debug builds only (P8 H1a-7, as `tests/devices_virtual_only.rs`): a release build ignores the
//! fake-tool hooks, so this target would start a real service that finds the real SDK or Xcode
//! and reads real phones.
#![cfg(debug_assertions)]

mod common;
#[path = "common/raw.rs"]
mod raw;

use std::time::{Duration, Instant};

use common::{Home, stderr};
use hostler::contract::claims::WorkspaceForget;
use hostler::contract::ranges::{
    RangeImportManifest, RangePoolDefine, RangePoolDefinition, RangePoolKind, RangePoolSet,
    RangesImport, RangesImportUndo,
};
use hostler::contract::wire::Request;
use raw::{Raw, runtime};
use serde_json::{Value, json};

const STANDARD: &str = "needs a person at a terminal. A person runs this; an agent asks the \
                        operator.";

/// One refusal: the method, its params with `person: false`, and the command the error names
/// (after `hostler`).
struct Case {
    method: &'static str,
    params: Value,
    command: String,
}

fn params(request: Request) -> Value {
    serde_json::to_value(request).unwrap()["params"].clone()
}

fn cases(present: &str, id: &str) -> Vec<Case> {
    let block = RangePoolDefinition {
        name: "stage-phones".into(),
        kind: RangePoolKind::Block,
        from: "+15550000000".into(),
        to: "+15550009999".into(),
        size: Some(100),
        reserved: Vec::new(),
    };
    vec![
        Case {
            method: "ranges.pool_define",
            params: params(Request::RangesPoolDefine(RangePoolDefine {
                definition: block,
                evict: Vec::new(),
                person: false,
            })),
            command: "ranges pool define stage-phones".into(),
        },
        Case {
            method: "ranges.pool_set",
            params: params(Request::RangesPoolSet(RangePoolSet {
                name: "ports".into(),
                from: "12100".into(),
                to: "12999".into(),
                evict: Vec::new(),
                person: false,
            })),
            command: "ranges pool set ports 12100-12999".into(),
        },
        Case {
            method: "ranges.import",
            params: params(Request::RangesImport(RangesImport {
                manifest: RangeImportManifest {
                    pools: Vec::new(),
                    burn: Vec::new(),
                    bindings: Vec::new(),
                },
                person: false,
            })),
            command: "ranges import <manifest.json>".into(),
        },
        Case {
            method: "ranges.import_undo",
            params: params(Request::RangesImportUndo(RangesImportUndo {
                import_id: "imp-1".into(),
                person: false,
            })),
            command: "ranges import --undo imp-1".into(),
        },
        Case {
            method: "workspace.forget",
            params: json!({
                "target": present,
                "expect_id": id,
                "drop_reservations": false,
                "person": false,
            }),
            command: format!("workspace forget {present} --expect-id {id}"),
        },
    ]
}

#[test]
fn person_only_methods_refuse_person_false() {
    let home = Home::new();
    home.start_service();
    // A registered workspace whose checkout exists: forgetting it needs a person.
    let checkout = home.make_repo("checkout");
    let info = home.workspace(&checkout).unwrap();
    runtime().block_on(async {
        let mut raw = Raw::connect(&home).await;
        for (i, case) in cases(&info.path, &info.id).into_iter().enumerate() {
            assert_eq!(case.params["person"], false, "{}", case.method);
            let params = case.params.to_string();
            let answer = raw.call(10 + i as u64, case.method, Some(&params)).await;
            let error = &answer["error"];
            assert_eq!(
                error["code"], "permission_denied",
                "{}: {answer}",
                case.method
            );
            assert_eq!(
                error["message"],
                format!("`hostler {}` {STANDARD}", case.command),
                "{}",
                case.method
            );
            assert_eq!(
                error["recovery"],
                format!("hostler {}", case.command),
                "{}",
                case.method
            );
            assert_eq!(error["details"]["command"], case.command.as_str());
            assert!(answer.get("result").is_none(), "{}: {answer}", case.method);
        }
    });
}

/// `workspace.forget` with `person: false`, through the client (its 60 s bound).
fn forget(home: &Home, target: &str, expect_id: &str) -> hostler::contract::HostlerError {
    try_forget(home, target, expect_id).expect_err("this forget is refused")
}

fn try_forget(
    home: &Home,
    target: &str,
    expect_id: &str,
) -> Result<Value, hostler::contract::HostlerError> {
    home.call(Request::WorkspaceForget(WorkspaceForget {
        target: target.into(),
        expect_id: expect_id.into(),
        drop_reservations: false,
        person: false,
    }))
}

/// H1a-4, H1a-5, over H1c's real handler: a registered id is resolved to its stored path before
/// the person decision. Only a checkout demonstrably gone (a missing leaf under its existing
/// parent) is forgotten without a person; a present or unreadable one needs a person; a
/// relative path or an unknown id is refused.
#[test]
fn forget_by_registered_id_needs_a_person_unless_the_checkout_is_gone() {
    use hostler::contract::ErrorCode;

    let home = Home::new();
    home.start_service();
    let present = home.make_repo("present");
    let gone = home.make_repo("gone");
    let present_id = home.workspace(&present).unwrap().id;
    let gone_info = home.workspace(&gone).unwrap();
    std::fs::remove_dir_all(&gone).unwrap();

    let e = forget(&home, &present_id, &present_id);
    assert_eq!(e.code, ErrorCode::PermissionDenied, "{e:?}");
    let command = format!("workspace forget {present_id} --expect-id {present_id}");
    assert_eq!(e.message, format!("`hostler {command}` {STANDARD}"));
    assert_eq!(e.recovery, Some(format!("hostler {command}")));
    // The same checkout named by its registered path.
    let path = home.workspace(&present).unwrap().path;
    assert_eq!(
        forget(&home, &path, &present_id).code,
        ErrorCode::PermissionDenied
    );

    // Gone: an agent forgets it by id, and it is forgotten.
    let forgotten = try_forget(&home, &gone_info.id, &gone_info.id).expect("forgotten");
    assert_eq!(forgotten["workspace_id"], json!(gone_info.id));
    assert_eq!(forgotten["path"], json!(gone_info.path));
    assert_eq!(forgotten["released"], json!([]));
    let e = forget(&home, &gone_info.id, &gone_info.id);
    assert_eq!(e.code, ErrorCode::BadRequest, "already forgotten: {e:?}");

    for target in ["relative/checkout", "ws-not-registered"] {
        let e = forget(&home, target, "ws-1");
        assert_eq!(e.code, ErrorCode::BadRequest, "{target}: {e:?}");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let locked = home.make_repo("locked/checkout");
        let locked_id = home.workspace(&locked).unwrap().id;
        let parent = locked.parent().unwrap().to_path_buf();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::metadata(&locked).is_err();
        let e = forget(&home, &locked_id, &locked_id);
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Root reads through a mode 000 directory: then the case proves nothing.
        if unreadable {
            assert_eq!(e.code, ErrorCode::PermissionDenied, "{e:?}");
        }
    }
}

/// H1a-6, strengthened by H1a-2-2: the person decision's probe runs off the runtime and off the
/// claims lock, and is bounded. The checkout is removed after registration and its parent kept,
/// so without the hook the path would be known to be gone and the forget would pass the person
/// gate: only the hung probe (a dead network mount) makes it need a person. While the forget
/// waits, a second connection is answered by `service.status` (the heavy lock), by
/// `claims.snapshot` (the claims lock, so the forget does not hold it across the probe) and by
/// `workspace.list` (still listing the workspace).
#[test]
fn a_hung_checkout_probe_needs_a_person_and_blocks_nobody() {
    use hostler::contract::ErrorCode;

    let home = Home::new();
    let dead = format!("deadmount-{}", uuid::Uuid::new_v4().simple());
    let out = home
        .hostler()
        .env("HOSTLER_TEST_PATH_PROBE_BLOCK", &dead)
        .args(["service", "start"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let repo = home.make_repo(&dead);
    let id = home.workspace(&repo).unwrap().id;
    std::fs::remove_dir_all(&repo).unwrap();
    assert!(repo.parent().unwrap().is_dir(), "the parent stays");
    std::thread::scope(|scope| {
        let forgot = scope.spawn(|| {
            let started = Instant::now();
            (forget(&home, &id, &id), started.elapsed())
        });
        // The probe hangs; the service still answers everyone else at once.
        std::thread::sleep(Duration::from_millis(500));
        let mut asked = 0;
        for _ in 0..3 {
            let started = Instant::now();
            home.call(Request::ServiceStatus).unwrap();
            // H1c-2-9: the claims lock is free while the probe hangs (`workspace.list` reads
            // the ranges connection, so it is no proof of that).
            home.call(Request::ClaimsSnapshot).unwrap();
            let rows = home.call(Request::WorkspaceList).unwrap();
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "{:?}",
                started.elapsed()
            );
            // The forget has not answered yet: its workspace is still listed.
            if !forgot.is_finished() {
                asked += 1;
                assert!(
                    rows.as_array()
                        .unwrap()
                        .iter()
                        .any(|r| r["id"] == json!(id)),
                    "{rows}"
                );
            }
        }
        assert!(
            asked > 0,
            "the forget answered before any read: no hung probe"
        );
        let (e, took) = forgot.join().unwrap();
        assert_eq!(e.code, ErrorCode::PermissionDenied, "{e:?}");
        assert_eq!(
            e.message,
            format!("`hostler workspace forget {id} --expect-id {id}` {STANDARD}")
        );
        // The 10 s probe limit at least, then bounded with room for a loaded machine.
        assert!(took >= Duration::from_secs(9), "{took:?}");
        assert!(took < Duration::from_secs(40), "{took:?}");
    });
}
