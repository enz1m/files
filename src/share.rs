//! Sharing on enzimOS Mobile (Files): the phone's share sheet (people, Linux apps, Android apps) is the
//! shell's, reached on the session bus (`dev.enzim.Share1.ShareFiles`).

/// Hands `files` to the share sheet. Err when nothing on this system offers sharing.
pub(crate) async fn share_files(files: Vec<String>) -> Result<(), String> {
    let connection = zbus::Connection::session().await.map_err(|e| e.to_string())?;
    connection
        .call_method(
            Some("dev.enzim.Share1"),
            "/dev/enzim/Share1",
            Some("dev.enzim.Share1"),
            "ShareFiles",
            &(files, String::new()),
        )
        .await
        .map(|_| ())
        .map_err(|e| match e {
            zbus::Error::MethodError(name, ..) if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown" => {
                "sharing isn't available here".to_owned()
            }
            other => other.to_string(),
        })
}
