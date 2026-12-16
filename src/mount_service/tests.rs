use super::*;

// The service refuses any secret that is not a sealed memfd, so a missing seal
// would make every password and passphrase fail.
#[test]
fn secrets_travel_in_sealed_memory_files() {
    use rustix::fs::SealFlags;
    use std::io::{Read, Write};
    let fd = sealed(b"correct horse").expect("sealed secret");
    let seals = rustix::fs::fcntl_get_seals(&fd).expect("seals");
    assert!(
        seals.contains(SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL)
    );
    let mut file = std::fs::File::from(fd);
    let mut text = String::new();
    file.read_to_string(&mut text).expect("read from the start");
    assert_eq!(text, "correct horse");
    assert!(
        file.write_all(b"x").is_err(),
        "the secret cannot be changed"
    );

    assert!(sealed(&[]).is_ok(), "an empty file means no password");
    assert!(sealed(&[b'a'; SECRET_LIMIT + 1]).is_err());
}

// Error replies that need the person (a password, a share, SMB1) must open
// the matching prompt with the data it needs; anything else stays a message.
#[test]
fn smb_account_is_separate_from_the_shared_folder_address() {
    let address = "smb://HOME;alex%40example@nas.local/Family%20Photos/";
    assert_eq!(
        smb_authority(address),
        Some(("nas.local", Some("HOME;alex%40example"), "Family%20Photos"))
    );
    assert_eq!(
        smb_account(address),
        Some(("alex@example".to_owned(), "HOME".to_owned()))
    );
    assert_eq!(
        smb_account("smb://nas.local/Family%20Photos"),
        Some((String::new(), String::new()))
    );
}

#[test]
fn share_browser_participates_in_folder_history_without_retaining_a_password() {
    use crate::{App, Msg, model::Screen, network::server_path};

    let (mut app, _) = App::new();
    let network = PathBuf::from(crate::services::NETWORK_VIEW_ROOT);
    let _ = app.update(Msg::NavigateScreen(Screen::Network, network.clone()));
    let activity = app.start_service_activity(
        enzui_core::operation_activity::ActivityKind::Other("Mount"),
        "Open server",
    );
    let id = storage_id("net-test");
    let path = server_path(&id);
    let _ = app.update(Msg::MountServiceFinished {
        name: "smb://nas.local".to_owned(),
        result: Err(ServiceError::ChooseShare(ShareRequest {
            id: "net-test".to_owned(),
            shares: vec![ShareChoice {
                name: "Photos".to_owned(),
                uri: "smb://nas.local/Photos".to_owned(),
                ..ShareChoice::default()
            }],
        })),
        plan: Some(ConnectPlan {
            login: Some(Login {
                username: "alex".to_owned(),
                domain: String::new(),
                password: SecretText::new("test".to_owned()),
            }),
            ..ConnectPlan::default()
        }),
        opening: true,
        id,
        activity,
    });
    assert_eq!(app.model.cwd, path);
    assert!(app.model.location_dialog.is_none());
    assert!(app.model.can_go_up());
    let _ = app.update(Msg::NavigateTo(PathBuf::from("/mnt/mock/Photos")));
    assert!(app.model.network.servers[&path].plan.login.is_none());
    assert_eq!(app.model.go_back(), Some((path, Screen::Network)));
    assert_eq!(app.model.go_back(), Some((network, Screen::Network)));
}

#[test]
fn format_requires_the_original_medium_and_matching_secrets() {
    let mut state = FormatState::new("disk".into(), "Pictures".into(), Some("exfat"));
    assert!(!state.ready());
    state.target = "original".into();
    assert!(state.ready());
    state.encrypt = true;
    assert!(!state.ready());
    state.secrets[0] = SecretText::new("first".into());
    state.secrets[1] = SecretText::new("second".into());
    assert!(!state.ready());
    state.secrets[1] = SecretText::new("first".into());
    assert!(state.ready());
    let request = state.request();
    assert_eq!(request.target, "original");
    assert!(request.passphrase.is_some());
    assert!(!format!("{request:?}").contains("first"));
}

#[test]
fn a_paired_servers_shares_are_listed_under_servers() {
    let snapshot = r#"{"items":[
        {"id":"net:1","kind":"network","label":"Photos","state":"mounted","mount_path":"/run/user/1000/net/photos","group":"tower"},
        {"id":"net:2","kind":"network","label":"NAS","state":"unmounted"},
        {"id":"usb:1","kind":"usb","label":"Stick","state":"unmounted","group":"tower"}
    ]}"#;
    let locations = super::locations(snapshot).unwrap();
    let section = |label: &str| {
        let location = locations.iter().find(|l| l.name == label).unwrap();
        crate::view::storage::section(location)
    };
    assert_eq!(section("Photos"), crate::i18n::tr("Servers"));
    assert_eq!(section("NAS"), crate::i18n::tr("Cloud and network"));
    // Only network locations belong to a server.
    assert_eq!(section("Stick"), crate::i18n::tr("Drives"));
}
