// Taking a drive out says it is safe to unplug and drops it from the lists.

use crate::devices::{DeviceOp, RemovableDevice};
use crate::message::Msg;
use crate::storage::{Inventory, Kind, Location};
use std::path::{Path, PathBuf};

const ID: &str = "uuid:qa";

fn usb(mount: Option<PathBuf>) -> Location {
    Location {
        id: "volume:qa".into(),
        name: "QAUSB".into(),
        kind: Kind::Usb,
        can_unmount: mount.is_some(),
        can_mount: mount.is_none(),
        mount,
        device: Some(PathBuf::from("/dev/sdz1")),
        can_eject: false,
        empty_media: false,
        read_only: false,
        disk_image: false,
        service: None,
    }
}

fn inventory(app: &mut crate::App, locations: Vec<Location>) {
    let _ = app.update(Msg::StorageLoaded(Ok(Inventory {
        locations,
        cloud: Vec::new(),
    })));
}

fn listed(app: &crate::App) -> bool {
    app.model
        .storage_locations
        .iter()
        .any(|location| location.name == "QAUSB")
}

fn english<T>(f: impl FnOnce() -> T) -> T {
    crate::i18n::for_locale("en-US".parse().unwrap()).scope(f)
}

fn browsing_the_drive(mount: &Path) -> crate::App {
    let (mut app, _) = crate::App::new_with_start_directory(
        crate::PersistenceRoots::disarmed(),
        false,
        Some(mount.to_path_buf()),
    );
    app.model.removable_devices = vec![RemovableDevice {
        id: ID.into(),
        device: PathBuf::from("/dev/sdz1"),
        drive: PathBuf::from("/dev/sdz"),
        label: "QAUSB".into(),
        size: 1 << 30,
        mount: Some(mount.to_path_buf()),
        ejectable: true,
        can_power_off: true,
    }];
    inventory(&mut app, vec![usb(Some(mount.to_path_buf()))]);
    app
}

#[test]
fn ejecting_a_usb_drive_reports_safe_removal_and_hides_its_volume() {
    english(|| {
        let scratch = tempfile::tempdir().unwrap();
        let mount = scratch.path().join("QAUSB");
        std::fs::create_dir(&mount).unwrap();
        let mut app = browsing_the_drive(&mount);
        assert!(listed(&app));

        // The drive's volumes unmount while the Eject is still running: that
        // is its own progress, not a drive that went missing.
        let volumes =
            crate::devices::drive_volumes(&app.model.removable_devices, Path::new("/dev/sdz1"));
        app.model.removals.begin(ID, volumes);
        inventory(&mut app, vec![usb(None)]);
        assert_ne!(
            app.model
                .status_message
                .as_deref()
                .map(crate::i18n::unisolated),
            Some("QAUSB is no longer available".to_owned())
        );
        assert!(!app.model.cwd.starts_with(&mount));

        let activity = app.start_file_activity(enzui_core::operation_activity::ActivityKind::Unmount, "Eject", 1);
        let toasts = app.toasts.len();
        let _ = app.update(Msg::DeviceActionFinished {
            id: ID.into(),
            op: DeviceOp::Eject,
            label: "QAUSB".into(),
            optical: false,
            activity,
            result: Ok(None),
        });
        assert_eq!(
            app.model
                .status_message
                .as_deref()
                .map(crate::i18n::unisolated),
            Some("QAUSB can be removed safely".to_owned())
        );
        assert_eq!(app.toasts.len(), toasts + 1);
        assert!(!listed(&app), "an ejected drive leaves the sidebar");

        // The system still lists the unmounted volume: it stays hidden until
        // the drive is unplugged, then shows again when plugged back in.
        inventory(&mut app, vec![usb(None)]);
        assert!(!listed(&app));
        inventory(&mut app, Vec::new());
        inventory(&mut app, vec![usb(None)]);
        assert!(listed(&app));
    });
}

#[test]
fn a_drive_that_leaves_on_its_own_is_still_announced() {
    english(|| {
        let scratch = tempfile::tempdir().unwrap();
        let mount = scratch.path().join("QAUSB");
        std::fs::create_dir(&mount).unwrap();
        let mut app = browsing_the_drive(&mount);
        inventory(&mut app, vec![usb(None)]);
        assert_eq!(
            app.model
                .status_message
                .as_deref()
                .map(crate::i18n::unisolated),
            Some("QAUSB is no longer available".to_owned())
        );
        // Not taken out here, so the unmounted volume stays listed.
        assert!(listed(&app));
    });
}

#[test]
fn an_optical_eject_keeps_the_drive_listed() {
    let mut removals = crate::devices::Removals::default();
    removals.begin(ID, vec![PathBuf::from("/dev/sdz1")]);
    removals.finish(ID, true);
    let mut disc = usb(None);
    disc.kind = Kind::Optical;
    assert!(!removals.hides(&disc));
    assert!(removals.hides(&usb(None)));
    // Mounted again, it shows and is forgotten.
    let mounted = usb(Some(PathBuf::from("/run/media/qa/QAUSB")));
    assert!(!removals.hides(&mounted));
    removals.settle(std::slice::from_ref(&mounted));
    assert!(!removals.hides(&usb(None)));
}
