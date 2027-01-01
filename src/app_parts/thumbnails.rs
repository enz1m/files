// Thumbnail scheduling.

use super::*;

impl App {
    // One trailing timer for the entire gesture. Keep cached previews and
    // retire offscreen work immediately, but do not feed codecs passing tiles.
    pub(crate) fn settle_grid_scroll(&mut self) -> Task<Msg> {
        const QUIET: std::time::Duration = std::time::Duration::from_millis(140);
        let Some(last) = self.grid_scroll_at.clone() else {
            return Task::none();
        };
        // Input can arrive between the timer firing and handling its reply.
        if last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .elapsed()
            >= QUIET
        {
            self.grid_scroll_at = None;
            return Task::none();
        }
        Task::perform(
            async move {
                loop {
                    let elapsed = last
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .elapsed();
                    if elapsed >= QUIET {
                        return;
                    }
                    crate::shell_work::delay(QUIET - elapsed).await;
                }
            },
            |()| Msg::GridScrollSettled,
        )
    }

    pub(crate) fn schedule_inspector(&mut self) -> Task<Msg> {
        if !self.model.details_open || self.model.selection.len() != 1 {
            return Task::none();
        }
        let Some(path) = self.model.selection.iter().next().cloned() else {
            return Task::none();
        };
        if self.model.inspector_pending.as_ref() == Some(&path) {
            return Task::none();
        }
        self.model.inspector_pending = Some(path.clone());
        if self
            .model
            .inspector_properties
            .as_ref()
            .is_some_and(|shown| shown.path != path)
        {
            self.model.inspector_properties = None;
        }
        Task::perform(
            crate::shell_work::run(move || {
                let info = services::build_properties(&path).ok();
                Msg::InspectorPropertiesReady { path, info }
            }),
            |message| message,
        )
    }

    pub(crate) fn schedule_thumbnails(&mut self) -> Task<Msg> {
        use std::collections::{BTreeMap, BTreeSet};
        if !self
            .model
            .shared
            .features
            .enabled(features::FeatureId::Thumbnails)
        {
            for (_, handle) in self
                .thumbnail_operations
                .drain()
                .collect::<std::collections::BTreeMap<_, _>>()
            {
                handle.abort();
            }
            self.thumbnail_queue.clear();
            self.model.thumbnails.clear();
            self.preview_cache.clear();
            return Task::none();
        }
        // Only realised entries' metadata: a per-path `.find()` in the full
        // inventory would cost O(total) on every scroll.
        let mut desired = BTreeMap::new();
        if self.model.screen == Screen::Directory && self.model.view_mode == model::ViewMode::Grid {
            let viewport = self.window_height.max(480.0);
            let geometry = self.model.grid_layout.get();
            if !geometry.is_resolved() {
                return Task::none();
            }
            let realised = view::grid::realised_range_for_geometry(
                self.model.visible_provider.len(),
                geometry,
                viewport,
                self.model.grid_scroll_y,
            );
            let tile = self.window_scale
                * view::grid::zoomed_glyph_size(&self.model, self.shared.themes.theme());
            for index in realised {
                let Some(projected) = self.model.visible_provider.item(index as u64) else {
                    continue;
                };
                if let Some(entry) = self.model.projected_entry(&projected) {
                    desired.insert(
                        entry.path.clone(),
                        (entry.mime.clone(), entry.size, entry.modified, tile),
                    );
                }
            }
        }
        // The inspector is a second consumer even in list view.
        if self.model.details_open
            && self.model.selection.len() == 1
            && let Some(path) = self.model.selection.iter().next()
            && let Some(entry) = self.model.entry_for_path(path)
        {
            // Most photos are up to half as wide again as they are high.
            let shown = self.window_scale * view::shell::DETAILS_PREVIEW_HEIGHT * 1.5;
            let tile = desired.get(&entry.path).map_or(0.0, |wanted| wanted.3);
            desired.insert(
                entry.path.clone(),
                (
                    entry.mime.clone(),
                    entry.size,
                    entry.modified,
                    shown.max(tile),
                ),
            );
        }

        desired.retain(|path, (mime, size, modified, _)| {
            thumbnail::eligible(path, mime, *size)
                && thumbnail::Version::new(*modified, *size).is_some()
        });
        let leaving: BTreeSet<_> = self
            .thumbnail_operations
            .keys()
            .chain(self.thumbnail_queue.keys())
            .chain(self.model.thumbnails.keys())
            .filter(|path| !desired.contains_key(*path))
            .cloned()
            .collect();
        for path in leaving {
            if let Some(handle) = self.thumbnail_operations.remove(&path) {
                handle.abort();
            }
            self.thumbnail_queue.remove(&path);
            // The view keeps only the realised tiles' previews; a ready one
            // stays in the byte-bounded preview cache, which decides how
            // many decoded pixels outlive their tiles.
            self.model.thumbnails.remove(&path);
            self.thumbnail_retries.remove(&path);
        }

        let mut tasks = Vec::new();
        // Tiles that show a preview with too few pixels, or the small picture
        // from inside the photo.
        let mut unsharp = Vec::new();
        for (path, (mime, size, modified, shown)) in desired {
            let Some(stamp) = thumbnail::stamp(path.clone(), modified, size) else {
                continue;
            };
            if self.thumbnail_operations.contains_key(&path)
                || self.thumbnail_queue.contains_key(&path)
            {
                continue;
            }
            let size = thumbnail::wanted_size(&mime, shown);
            let request = thumbnail::Request {
                stamp,
                mime,
                size,
                quick: true,
            };
            let version = request.stamp.version;
            match self.model.thumbnails.get(&path) {
                Some(state) if state.version() != version => {
                    self.thumbnail_retries.remove(&path);
                }
                Some(model::ThumbnailState::Ready { size: has, .. }) if *has < size => {
                    if (self.thumbnail_retries.get(&path))
                        .is_none_or(|(due, _)| *due <= std::time::Instant::now())
                    {
                        unsharp.push(request);
                    }
                    continue;
                }
                Some(_) => continue,
                None => {}
            }
            // This version was seen before: shown at once, no decode.
            let seen = std::iter::once(size)
                .chain(thumbnail::SIZES.into_iter().rev())
                .chain([thumbnail::SMALL_PICTURE])
                .find_map(|size| {
                    let handle = self.preview_cache.get(&(path.clone(), version, size))?;
                    Some((size, handle))
                });
            if let Some((has, handle)) = seen {
                self.model.thumbnails.insert(
                    path,
                    model::ThumbnailState::Ready {
                        version,
                        size: has,
                        handle,
                    },
                );
                if has < size {
                    unsharp.push(request);
                }
                continue;
            }
            self.model
                .thumbnails
                .insert(path.clone(), model::ThumbnailState::Loading(version));
            self.thumbnail_queue.insert(path, request);
        }

        if self.grid_scroll_at.is_some() && self.model.view_mode == model::ViewMode::Grid {
            return Task::none();
        }
        // Promotion is the only place a blocking worker is created, which caps
        // active GStreamer pipelines at three instead of one per tile.
        let busy = self.thumbnail_operations.len();
        let available = thumbnail::MAX_CONCURRENT_DECODES.saturating_sub(busy);
        // Sharper previews only get the workers that first previews leave free.
        let free = available.saturating_sub(self.thumbnail_queue.len());
        self.thumbnail_queue
            .extend(unsharp.into_iter().take(free).map(|mut request| {
                request.quick = false;
                (request.stamp.path.clone(), request)
            }));
        let now = std::time::Instant::now();
        let waits = (self.thumbnail_retries.values())
            .filter_map(|(due, _)| due.checked_duration_since(now))
            .filter(|wait| !wait.is_zero());
        if !self.thumbnail_retry_armed
            && let Some(wait) = waits.min()
        {
            self.thumbnail_retry_armed = true;
            // Bounded, as another file may fail and be due earlier.
            let wait = wait.min(std::time::Duration::from_secs(4));
            tasks.push(Task::perform(crate::shell_work::delay(wait), |()| {
                Msg::ThumbnailRetryDue
            }));
        }
        let promote: Vec<_> = self
            .thumbnail_queue
            .keys()
            .take(available)
            .cloned()
            .collect();
        // `None` means the cache authority is unavailable: decode in memory with
        // no cache I/O. Revalidation failure here is permanent, so no later pass
        // reacquires by pathname.
        if promote.is_empty() {
            return Task::batch(tasks);
        }
        let cache_root_opt = self.durable_cache_root_for_dispatch();
        for path in promote {
            let Some(request) = self.thumbnail_queue.remove(&path) else {
                continue;
            };
            let cache = cache_root_opt.clone();
            let (task, handle) = Task::perform(
                thumbnail::decode_visible(request, cache),
                Msg::ThumbnailLoaded,
            )
            .abortable();
            self.thumbnail_operations.insert(path, handle);
            tasks.push(task);
        }
        Task::batch(tasks)
    }

    // The files an open dialog shows, with the type and time to decode them by.
    fn dialog_preview_items(&self) -> Vec<(PathBuf, String, u64, Option<std::time::SystemTime>)> {
        if let Some(conflict) = self
            .model
            .conflicts
            .as_ref()
            .and_then(|queue| queue.current.as_ref())
        {
            return [
                (&conflict.dst, &conflict.dst_info),
                (&conflict.src, &conflict.src_info),
            ]
            .map(|(path, info)| (path.clone(), info.mime.clone(), info.size, info.modified))
            .into();
        }
        if let Some(entry) = (self.model.open_with.as_ref())
            .and_then(|state| self.model.entry_for_path(state.files.last()?))
        {
            return vec![(
                entry.path.clone(),
                entry.mime.clone(),
                entry.size,
                entry.modified,
            )];
        }
        self.model
            .properties
            .as_ref()
            .map(|info| {
                (
                    info.path.clone(),
                    info.mime_type.clone(),
                    info.size_bytes,
                    info.modified,
                )
            })
            .into_iter()
            .collect()
    }

    // Decodes the open dialog's previews and drops them when it closes.
    pub(crate) fn schedule_dialog_previews(&mut self) -> Task<Msg> {
        let items = if self
            .model
            .shared
            .features
            .enabled(features::FeatureId::Thumbnails)
        {
            self.dialog_preview_items()
        } else {
            Vec::new()
        };
        self.model
            .dialog_previews
            .retain(|path, _| items.iter().any(|(wanted, ..)| wanted == path));
        let mut tasks = Vec::new();
        for (path, mime, size, modified) in items {
            if !thumbnail::eligible(&path, &mime, size) {
                continue;
            }
            let Some(stamp) = thumbnail::stamp(path.clone(), modified, size) else {
                continue;
            };
            if self
                .model
                .dialog_previews
                .get(&path)
                .is_some_and(|state| state.version() == stamp.version)
            {
                continue;
            }
            self.model
                .dialog_previews
                .insert(path, model::ThumbnailState::Loading(stamp.version));
            tasks.push(Task::perform(
                thumbnail::decode_large(thumbnail::Request {
                    stamp,
                    mime,
                    size: thumbnail::LARGE_SIZE,
                    quick: false,
                }),
                Msg::DialogPreviewLoaded,
            ));
        }
        Task::batch(tasks)
    }

    pub(crate) fn dialog_preview_loaded(&mut self, outcome: thumbnail::Outcome) {
        // A reply for a closed dialog or an older version of the file is stale.
        if let Some(state) = self.model.dialog_previews.get_mut(&outcome.stamp.path)
            && state.version() == outcome.stamp.version
        {
            let version = outcome.stamp.version;
            let size = outcome.size;
            *state = match outcome.result {
                Ok(handle) => model::ThumbnailState::Ready {
                    version,
                    size,
                    handle,
                },
                Err(_) => model::ThumbnailState::Failed(version),
            };
        }
    }
}
