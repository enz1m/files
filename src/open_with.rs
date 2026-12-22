// The Open With dialog's state and the order apps are offered in, also for the menu.

use crate::mime_query::{DesktopApplication, MimeQueryOutcome};
use enzui_widgets::app_chooser::{AppChoice, AppChooserState, file_kind};
use std::path::PathBuf;

// Names the chooser's search field and its list.
pub(crate) const CHOOSER_ID: &str = "files-app-open-with";

pub(crate) const COMMAND_ID: &str = "files-app-open-with-command";

// Apps the menu offers besides the default one.
const MENU_APPS: usize = 3;

// An app as it is offered for one type of file.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Offer<'a> {
    pub(crate) app: &'a DesktopApplication,
    pub(crate) is_default: bool,
    // When it last opened such a file from here, in Unix seconds.
    pub(crate) used: Option<u64>,
}

impl Offer<'_> {
    // An app the person already used for this type opens it, whatever it says.
    fn opens(&self) -> bool {
        self.app.opens || self.is_default || self.used.is_some()
    }
}

// The default app, then those used for this type, latest first, then the rest
// in the order the system prefers them.
fn offers(outcome: &MimeQueryOutcome) -> Vec<Offer<'_>> {
    let default = outcome.default.as_ref().ok().and_then(Option::as_deref);
    let mut offers: Vec<_> = outcome
        .applications
        .iter()
        .flatten()
        .map(|app| Offer {
            app,
            is_default: default == Some(app.desktop_id.as_str()),
            used: outcome
                .recent
                .iter()
                .find(|(id, _)| *id == app.desktop_id)
                .map(|(_, at)| *at),
        })
        .collect();
    offers.sort_by_key(|offer| (!offer.is_default, std::cmp::Reverse(offer.used)));
    offers
}

// The few apps the menu shows directly.
pub(crate) fn menu_offers(outcome: &MimeQueryOutcome) -> Vec<Offer<'_>> {
    let mut offers = offers(outcome);
    offers.retain(Offer::opens);
    let shown = MENU_APPS + usize::from(offers.first().is_some_and(|first| first.is_default));
    offers.truncate(shown);
    offers
}

// How long ago `used` was, in days of the local calendar.
fn used_note(used: u64) -> Option<String> {
    let day =
        |at: &glib::DateTime| at.to_unix().saturating_add(at.utc_offset().as_seconds()) / 86_400;
    let now = glib::DateTime::now_local().ok()?;
    let used = glib::DateTime::from_unix_local(i64::try_from(used).ok()?).ok()?;
    match day(&now).saturating_sub(day(&used)) {
        ..=0 => Some(crate::i18n::tr("Used today").to_owned()),
        1 => Some(crate::i18n::tr("Used yesterday").to_owned()),
        days @ 2..=60 => Some(crate::i18n::format(
            "files-open-with-used",
            &[("days", days.to_string())],
        )),
        _ => None,
    }
}

fn choices(outcome: &MimeQueryOutcome) -> Vec<AppChoice> {
    let mut offers = offers(outcome);
    offers.sort_by_cached_key(|offer| {
        (
            !offer.is_default,
            std::cmp::Reverse(offer.used),
            offer.app.name.to_lowercase(),
        )
    });
    offers
        .into_iter()
        .map(|offer| AppChoice {
            id: offer.app.desktop_id.clone(),
            name: offer.app.name.clone(),
            icon: offer.app.icon.clone(),
            opens: offer.opens(),
            note: if offer.is_default {
                Some(crate::i18n::tr("Default").to_owned())
            } else {
                offer.used.and_then(used_note)
            },
        })
        .collect()
}

// The Open With dialog.
#[derive(Clone, Debug)]
pub(crate) struct OpenWithState {
    // The files to open; the one the dialog was opened on comes last.
    pub(crate) files: Vec<PathBuf>,
    pub(crate) mime: String,
    pub(crate) apps: AppChooserState,
    // The installed apps have not been read yet.
    pub(crate) loading: bool,
    // Why they could not be read.
    pub(crate) failure: Option<String>,
    // The chosen app becomes the default for this type.
    pub(crate) always: bool,
    // The typed command, while the dialog asks for one instead of an app.
    pub(crate) command: Option<String>,
}

impl OpenWithState {
    pub(crate) fn new(files: Vec<PathBuf>, mime: impl Into<String>) -> Self {
        let mime = mime.into();
        let name = files.last().map(|path| file_name(path)).unwrap_or_default();
        Self {
            apps: AppChooserState::new(file_kind(&mime, &name), Vec::new()),
            files,
            mime,
            loading: true,
            failure: None,
            always: false,
            command: None,
        }
    }

    pub(crate) fn apply_query(&mut self, outcome: &MimeQueryOutcome) {
        self.loading = false;
        self.failure = outcome.applications.as_ref().err().cloned();
        self.apps.replace(choices(outcome));
    }

    pub(crate) fn title(&self) -> String {
        let name = match self.files.as_slice() {
            [file] => file_name(file),
            files => crate::i18n::format(
                "files-open-with-files",
                &[("count", files.len().to_string())],
            ),
        };
        crate::i18n::format("files-open-with-title", &[("name", name)])
    }

    pub(crate) fn subtitle(&self) -> String {
        if self.command.is_some() {
            return crate::i18n::tr("The file is added at the end of the command.").to_owned();
        }
        let id = match self.apps.apps().iter().filter(|app| app.opens).count() {
            _ if self.loading => "files-open-with-looking",
            0 => "files-open-with-none",
            1 => "files-open-with-one",
            _ => "files-open-with-many",
        };
        let count = self.apps.apps().iter().filter(|app| app.opens).count();
        crate::i18n::format(
            id,
            &[
                ("count", count.to_string()),
                ("kind", self.apps.kind().to_owned()),
            ],
        )
    }

    // Whether the type says enough about the file to have a default app.
    pub(crate) fn can_remember(&self) -> bool {
        !matches!(self.mime.as_str(), "" | "application/octet-stream")
    }

    // Whether Open has something to do.
    pub(crate) fn can_open(&self) -> bool {
        match &self.command {
            Some(command) => !command.trim().is_empty(),
            None => self.apps.selected().is_some(),
        }
    }
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}
