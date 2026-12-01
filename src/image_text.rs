use crate::{App, Msg, ToastTone, i18n};
use enzui_ai::{Error, Image};
use iced::{Task, task::Handle};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::PathBuf;

#[derive(Default)]
pub(crate) struct State {
    parent_exports: Option<enzui_widgets::export_pool::ExportPoolOwner>,
    generation: u64,
    request: Option<Handle>,
}

#[derive(Clone, Debug)]
pub(crate) enum ImageTextError {
    Missing,
    Disabled,
    Denied,
    Busy,
    Cancelled,
    Failed,
    Parent,
}

impl From<Error> for ImageTextError {
    fn from(error: Error) -> Self {
        match error {
            Error::NotInstalled { .. } | Error::Unavailable => Self::Missing,
            Error::Disabled => Self::Disabled,
            Error::Denied => Self::Denied,
            Error::Busy { .. } => Self::Busy,
            Error::Cancelled => Self::Cancelled,
            _ => Self::Failed,
        }
    }
}

impl App {
    pub(crate) fn copy_image_text(&mut self, path: PathBuf) -> Task<Msg> {
        self.image_text.generation = self.image_text.generation.wrapping_add(1);
        let generation = self.image_text.generation;
        let job = move |parent| {
            Task::perform(read_image(path.clone(), parent), move |result| {
                Msg::ImageTextReady(generation, result)
            })
        };
        let task = if std::path::Path::new("/.flatpak-info").exists() {
            with_parent(
                &mut self.image_text.parent_exports,
                generation,
                move |parent| match parent {
                    Some(parent) => job(Some(parent)),
                    None => {
                        Task::done(Msg::ImageTextReady(generation, Err(ImageTextError::Parent)))
                    }
                },
            )
        } else {
            job(None)
        };
        let (task, handle) = task.abortable();
        self.image_text.request = Some(handle.abort_on_drop());
        task
    }

    pub(crate) fn image_text_ready(
        &mut self,
        generation: u64,
        result: Result<String, ImageTextError>,
    ) -> Task<Msg> {
        if self.image_text.generation != generation || self.image_text.request.take().is_none() {
            return Task::none();
        }
        let status = match result {
            Ok(text) if !text.trim().is_empty() => {
                self.post_status(i18n::tr("Image text copied"), ToastTone::Info);
                return iced::clipboard::write(text).discard();
            }
            Ok(_) => "No text found in the image",
            Err(ImageTextError::Missing) => {
                "Install text recognition in Settings to copy image text"
            }
            Err(ImageTextError::Disabled) => "Text recognition is disabled in Settings",
            Err(ImageTextError::Denied) => "Text recognition access was denied",
            Err(ImageTextError::Busy) => "Local AI is busy. Try again in a moment.",
            Err(ImageTextError::Cancelled) => return Task::none(),
            Err(ImageTextError::Parent) => "The AI permission prompt could not open",
            Err(ImageTextError::Failed) => "Could not read text from the image",
        };
        self.post_status(i18n::tr(status), ToastTone::Warning);
        Task::none()
    }
}

async fn read_image(
    path: PathBuf,
    parent: Option<enzui_wayland::ParentExport>,
) -> Result<String, ImageTextError> {
    let image = tokio::task::spawn_blocking(move || {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
        }
        Image::from_file(&file)
    })
    .await
    .map_err(|_| ImageTextError::Failed)?
    .map_err(|_| ImageTextError::Failed)?;
    let options = parent
        .as_ref()
        .map_or_else(enzui_ai::Options::new, |parent| {
            enzui_ai::Options::new().parent_window(parent.parent_handle().as_str())
        });
    let page = enzui_ai::Client::session()
        .await?
        .ocr(image, options)
        .await?
        .result()
        .await?;
    drop(parent);
    Ok(page.text)
}

fn with_parent(
    exports: &mut Option<enzui_widgets::export_pool::ExportPoolOwner>,
    generation: u64,
    submit: impl FnMut(Option<enzui_wayland::ParentExport>) -> Task<Msg> + Send + Clone + 'static,
) -> Task<Msg> {
    let pool = exports
        .get_or_insert_with(|| {
            enzui_widgets::export_pool::ExportPoolOwner::start()
                .unwrap_or_else(|_| enzui_widgets::export_pool::ExportPoolOwner::unavailable())
        })
        .dispatcher();
    iced::window::latest().then(move |window| {
        let mut submit = submit.clone();
        let Some(window) = window else {
            return submit(None);
        };
        enzui_widgets::portal_parent::export_parent_task(
            &pool,
            generation,
            window,
            enzui_core::portal::cancel::PortalCancel::new(),
            std::time::Duration::from_secs(3),
        )
        .then(move |handoff| {
            let export = handoff
                .take()
                .and_then(|settlement| settlement.into_result().ok())
                .and_then(|adoption| match adoption {
                    enzui_wayland::ParentAdoption::Parented { export, .. } => Some(export),
                    _ => None,
                });
            submit(export)
        })
    })
}
