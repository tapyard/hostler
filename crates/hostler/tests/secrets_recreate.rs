//! The server installs a fresh connection grant even across unlocked → unlocked.
mod common;

use common::Home;
use hostler::client::Client;
use hostler::contract::ErrorCode;
use hostler::contract::secrets::{
    ImportArchiveRequest, MaterializedSecret, RecreateRequest, SecretSet, UnlockOutcome,
};
use hostler::contract::wire::Request;
use hostler::secrets::value::SecretValue;

#[test]
fn recreate_grants_the_socket_and_a_failed_import_preserves_it() {
    let home = Home::new();
    home.unlock_new("previous-master");
    let repo = home.make_repo("app");
    home.approve(&repo);
    let project = hostler::project::current(&repo).unwrap().project;
    let paths = home.paths();
    let before = std::fs::read(&paths.kdbx).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut socket = Client::connect(&paths).await.unwrap();
        let password = SecretValue::new("new-master-canary".into());
        let reply = socket
            .call(Request::SecretsRecreate(RecreateRequest {
                confirm: "recreate".into(),
                key_file: None,
                password: password.clone(),
            }))
            .await
            .unwrap();
        let result: UnlockOutcome = serde_json::from_value(reply).unwrap();
        assert!(result.status.as_of_seq > 0);
        assert!(std::fs::read(&result.status.replaced_files[0]).unwrap() == before);
        let value = SecretValue::new("new-value-canary".into());
        socket
            .call(Request::SecretSet(SecretSet {
                project: project.clone(),
                name: "KEY".into(),
                value: value.clone(),
            }))
            .await
            .unwrap();
        let reveal = Request::SecretReveal {
            project: project.clone(),
            name: "KEY".into(),
        };
        let mut unrelated = Client::connect(&paths).await.unwrap();
        let denied = unrelated
            .call_sensitive::<MaterializedSecret>(reveal.clone())
            .await
            .unwrap_err();
        assert_eq!(denied.code, ErrorCode::ProofRequired);
        let bad = socket
            .call(Request::SecretsImportArchive(ImportArchiveRequest {
                path: hostler::project::display_path(&paths.home.join("absent.zip")),
                password,
                key_file: None,
                new_vault: None,
                projects: vec![],
            }))
            .await
            .unwrap_err();
        assert_eq!(bad.code, ErrorCode::BadRequest);
        let got: MaterializedSecret = socket.call_sensitive(reveal).await.unwrap();
        assert!(got.value == value);
    });
    for file in std::fs::read_dir(paths.log_dir).unwrap().flatten() {
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert!(!text.contains("canary") && !text.contains("previous-master"));
    }
}
