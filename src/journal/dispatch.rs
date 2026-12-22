// Inverse dispatch: route each InverseOp to its rename, trash, or move worker
// with identity verification.
use super::rollback::{
    rollback_after_mismatch, rollback_after_twin_retire_failure, rollback_after_twin_substitution,
    rollback_payload_after_publish_failure,
};
use super::{InodeIdent, InverseConflict, InverseHooks, InverseOp, InverseResult};
use std::path::Path;

pub(super) fn dispatch_inverse(op: &InverseOp, hooks: InverseHooks) -> InverseResult {
    match op {
        InverseOp::Rename {
            from,
            to,
            expected_from_inode,
        } => rename_dispatch(from, to, expected_from_inode, hooks),
        InverseOp::RestoreFromTrash {
            trashed_path,
            info_path,
            origin,
            expected_trashed_inode,
            expected_info_bytes,
        } => trash_dispatch(
            trashed_path,
            info_path,
            origin,
            expected_trashed_inode,
            expected_info_bytes,
            hooks,
        ),
        InverseOp::TrashPayload {
            origin,
            trashed_path,
            info_path,
            expected_from_inode,
            info_bytes,
        } => trash_publish_dispatch(
            origin,
            trashed_path,
            info_path,
            expected_from_inode,
            info_bytes,
            hooks,
        ),
        InverseOp::Move {
            from,
            to,
            expected_from_inode,
        } => move_dispatch(from, to, expected_from_inode, hooks),
        InverseOp::RemoveCopy { dst, expected } => remove_copy_dispatch(dst, expected, hooks),
        InverseOp::UndoReplace {
            src,
            dst,
            copied,
            incoming,
            displaced,
        } => undo_replace_dispatch(src, dst, *copied, incoming, displaced, hooks),
        InverseOp::NotRedoable => {
            InverseResult::Failed(crate::i18n::tr("Nothing to redo").to_owned())
        }
    }
}

// Where Undo put the incoming item while the displaced one returns.
enum Parked {
    // Renamed back to the move's source.
    Source,
    // Copied back across filesystems to the move's source and removed from `dst`.
    SourceCopied,
    // Renamed to a private sibling of `dst`, trashed after the return.
    Aside(std::path::PathBuf),
}

// The incoming item leaves `dst` before the displaced item returns, so both
// always have a name. A failed return renames the incoming item back.
fn undo_replace_dispatch(
    src: &Path,
    dst: &Path,
    copied: bool,
    incoming: &InodeIdent,
    displaced: &super::Displaced,
    hooks: InverseHooks,
) -> InverseResult {
    use super::Displaced;
    if let Err(conflict) = verify_identity(dst, incoming) {
        return InverseResult::Conflict(conflict);
    }
    let displaced_check = match displaced {
        Displaced::Trashed {
            trashed_path,
            info_path,
            trashed_inode,
            ..
        } => {
            if !nofollow_exists(trashed_path) {
                return InverseResult::Conflict(InverseConflict::TrashItemUnavailable {
                    trashed_path: trashed_path.clone(),
                    info_path: info_path.clone(),
                });
            }
            verify_identity(trashed_path, trashed_inode)
        }
        Displaced::Kept { at, inode } => verify_identity(at, inode),
    };
    if let Err(conflict) = displaced_check {
        return InverseResult::Conflict(conflict);
    }
    if !copied && nofollow_exists(src) {
        return InverseResult::Conflict(InverseConflict::DestinationOccupied {
            to: src.to_path_buf(),
        });
    }
    (hooks.after_precheck)(dst);
    let parked = match park_incoming(src, dst, copied, incoming, hooks) {
        Ok(parked) => parked,
        Err(result) => return result,
    };
    let restored = match displaced {
        Displaced::Trashed {
            trashed_path,
            info_path,
            trashed_inode,
            info_bytes,
        } => trash_dispatch(
            trashed_path,
            info_path,
            dst,
            trashed_inode,
            info_bytes,
            hooks,
        ),
        Displaced::Kept { at, inode } => rename_dispatch(at, dst, inode, hooks),
    };
    if restored != InverseResult::Applied {
        let parked_at = match &parked {
            Parked::Source | Parked::SourceCopied => src.to_path_buf(),
            Parked::Aside(aside) => aside.clone(),
        };
        if matches!(parked, Parked::SourceCopied) {
            // Copying back again could fail the same way; both items keep a name.
            return InverseResult::Conflict(InverseConflict::RollbackUncertain {
                at: parked_at,
                detail: describe_result(&restored),
            });
        }
        return match crate::services::rename_reversing(&parked_at, dst) {
            Ok(()) => restored,
            Err(detail) => InverseResult::Conflict(InverseConflict::RollbackUncertain {
                at: parked_at,
                detail,
            }),
        };
    }
    match parked {
        Parked::Aside(aside) => {
            if let Err(e) = retire_parked_copy(&aside, dst) {
                return InverseResult::Failed(crate::i18n::format(
                    "files-cleanup-incomplete-residue-at-could-not-abac9d1d",
                    &[("arg0", aside.display().to_string()), ("e", e)],
                ));
            }
            if let Err(e) = (hooks.sync_parent_impl)(dst) {
                return InverseResult::Failed(e.to_string());
            }
        }
        Parked::Source => {
            if let Err(e) = (hooks.sync_parent_impl)(src) {
                return InverseResult::Failed(e.to_string());
            }
        }
        Parked::SourceCopied => {}
    }
    InverseResult::Applied
}

fn remove_copy_dispatch(dst: &Path, expected: &InodeIdent, hooks: InverseHooks) -> InverseResult {
    let aside = match park_incoming(dst, dst, true, expected, hooks) {
        Ok(Parked::Aside(aside)) => aside,
        Ok(Parked::Source | Parked::SourceCopied) => return InverseResult::Applied,
        Err(result) => return result,
    };
    if let Err(e) = retire_parked_copy(&aside, dst) {
        return InverseResult::Failed(crate::i18n::format(
            "files-cleanup-incomplete-residue-at-could-not-abac9d1d",
            &[("arg0", aside.display().to_string()), ("e", e)],
        ));
    }
    match (hooks.sync_parent_impl)(dst) {
        Ok(()) => InverseResult::Applied,
        Err(e) => InverseResult::Failed(e.to_string()),
    }
}

// The identity check cannot see edits made in place since the copy, and the
// source may be gone, so the undone copy goes to the Trash under its
// destination name. It is removed only where that filesystem has no Trash.
fn retire_parked_copy(aside: &Path, dst: &Path) -> Result<(), String> {
    use crate::trash::{PublishCustody, TrashError};
    let Some(home) = crate::trash::replacement_home() else {
        return crate::services::remove_copied_stage(aside).map_err(|e| e.to_string());
    };
    match crate::trash::move_to_trash_as(aside, dst, &home) {
        Ok(_) => Ok(()),
        Err(
            err @ TrashError::Pending {
                custody:
                    PublishCustody::Destination | PublishCustody::Both | PublishCustody::Uncertain,
                ..
            },
        ) => Err(err.status_line(dst)),
        Err(_) if nofollow_exists(aside) => {
            crate::services::remove_copied_stage(aside).map_err(|e| e.to_string())
        }
        Err(err) => Err(err.status_line(dst)),
    }
}

fn park_incoming(
    src: &Path,
    dst: &Path,
    copied: bool,
    incoming: &InodeIdent,
    hooks: InverseHooks,
) -> Result<Parked, InverseResult> {
    if copied {
        let aside = crate::services::reserve_unused_sibling(dst, "files-app-undo")
            .map_err(|e| InverseResult::Failed(e.to_string()))?;
        return match rename_dispatch(dst, &aside, incoming, hooks) {
            InverseResult::Applied => Ok(Parked::Aside(aside)),
            other => Err(other),
        };
    }
    match (hooks.same_fs_rename_impl)(dst, src) {
        Ok(()) => match InodeIdent::of(src) {
            Ok(actual) if actual == *incoming => Ok(Parked::Source),
            actual => Err(rollback_after_mismatch(
                dst,
                src,
                incoming,
                actual.ok(),
                hooks,
            )),
        },
        Err(err) if crate::services::is_cross_filesystem_error(&err) => match copy_back(dst, src) {
            InverseResult::Applied => Ok(Parked::SourceCopied),
            other => Err(other),
        },
        Err(err) => Err(classify_rename_error(&err.to_string(), src)),
    }
}

// The forward move copied across filesystems; copy back without replacing
// anything, removing `from` only once `to` is published.
fn copy_back(from: &Path, to: &Path) -> InverseResult {
    if nofollow_exists(to) {
        return InverseResult::Conflict(InverseConflict::DestinationOccupied {
            to: to.to_path_buf(),
        });
    }
    match crate::services::move_without_replacing(from, to) {
        Ok(()) => InverseResult::Applied,
        Err(detail) if nofollow_exists(from) && !nofollow_exists(to) => {
            InverseResult::Failed(detail)
        }
        Err(detail) => InverseResult::Conflict(InverseConflict::RollbackUncertain {
            at: to.to_path_buf(),
            detail,
        }),
    }
}

fn describe_result(result: &InverseResult) -> String {
    match result {
        InverseResult::Applied => String::new(),
        InverseResult::Conflict(conflict) => format!("{conflict:?}"),
        InverseResult::Failed(detail) => detail.clone(),
    }
}

fn rename_dispatch(
    from: &Path,
    to: &Path,
    expected: &InodeIdent,
    hooks: InverseHooks,
) -> InverseResult {
    if let Err(conflict) = verify_identity(from, expected) {
        return InverseResult::Conflict(conflict);
    }
    (hooks.after_precheck)(from);
    if let Err(err) = crate::services::rename_reversing(from, to) {
        return classify_rename_error(&err, to);
    }
    (hooks.after_inverse)(from, to);
    match InodeIdent::of(to) {
        Ok(actual) if actual == *expected => InverseResult::Applied,
        Ok(actual) => rollback_after_mismatch(from, to, expected, Some(actual), hooks),
        Err(_) => rollback_after_mismatch(from, to, expected, None, hooks),
    }
}

// Nofollow existence probe. A dangling symlink counts as present
// because it has a directory entry.
fn nofollow_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn trash_dispatch(
    trashed_path: &Path,
    info_path: &Path,
    origin: &Path,
    expected_payload: &InodeIdent,
    expected_info_bytes: &[u8],
    hooks: InverseHooks,
) -> InverseResult {
    if !nofollow_exists(trashed_path) {
        return InverseResult::Conflict(InverseConflict::TrashItemUnavailable {
            trashed_path: trashed_path.to_path_buf(),
            info_path: info_path.to_path_buf(),
        });
    }
    if let Err(conflict) = verify_identity(trashed_path, expected_payload) {
        return InverseResult::Conflict(conflict);
    }
    (hooks.after_precheck)(trashed_path);
    let retained_root = trashed_path
        .parent()
        .and_then(Path::parent)
        .and_then(|root| crate::trash::try_admit_existing_trash_root(root, false));
    let entry = crate::trash::TrashEntry {
        trashed_path: trashed_path.to_path_buf(),
        info_path: info_path.to_path_buf(),
        original_path: origin.to_path_buf(),
        name: origin
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        deletion_date: String::new(),
        retained_root,
        mime: String::new(),
    };
    use crate::trash::{PublishCustody, RestoreError};
    // The twin at `info_path` survives payload rollback. `Pending { custody: Source }`
    // put no bytes at `origin` and collapses into `Failed`; other custody may have,
    // so it becomes `TrashUndoSettlementUncertain` and the twin is kept.
    let restored = match crate::trash::restore_payload_with_outcome(
        &entry,
        Some((expected_payload.dev, expected_payload.ino)),
    ) {
        Ok(outcome) => outcome,
        Err(RestoreError::DestinationOccupied { at }) => {
            return InverseResult::Conflict(InverseConflict::DestinationOccupied { to: at });
        }
        Err(RestoreError::ParentUnavailable { parent }) => {
            return InverseResult::Conflict(InverseConflict::ParentUnavailable { parent });
        }
        Err(RestoreError::OriginalLocationUnknown) => {
            return InverseResult::Conflict(InverseConflict::ParentUnavailable {
                parent: origin
                    .parent()
                    .map_or_else(|| origin.to_path_buf(), Path::to_path_buf),
            });
        }
        Err(RestoreError::SourceIdentityChanged) => {
            return InverseResult::Conflict(InverseConflict::IdentityChanged {
                path: trashed_path.to_path_buf(),
                expected: *expected_payload,
                actual: InodeIdent::of(trashed_path).ok(),
            });
        }
        Err(RestoreError::Pending {
            custody: PublishCustody::Source,
            diagnostic,
        }) => return InverseResult::Failed(diagnostic),
        Err(RestoreError::Pending {
            custody: _,
            diagnostic,
        }) => {
            return InverseResult::Conflict(InverseConflict::TrashUndoSettlementUncertain {
                payload_at: origin.to_path_buf(),
                twin_at: info_path.to_path_buf(),
                detail: diagnostic,
            });
        }
        Err(other) => return InverseResult::Failed(other.to_string()),
    };
    (hooks.after_inverse)(trashed_path, origin);
    let post_check = InodeIdent::of(origin);
    if restored.copied_across_devices {
        match &post_check {
            Ok(actual)
                if (actual.dev, actual.ino) == restored.destination_identity
                    && actual.kind == expected_payload.kind => {}
            _ => {
                return InverseResult::Conflict(InverseConflict::TrashUndoSettlementUncertain {
                    payload_at: origin.to_path_buf(),
                    twin_at: info_path.to_path_buf(),
                    detail: "restored entry identity changed after cross-filesystem copy"
                        .to_owned(),
                });
            }
        }
    } else {
        match &post_check {
            Ok(actual) if actual == expected_payload => {}
            Ok(actual) => {
                return rollback_after_mismatch(
                    trashed_path,
                    origin,
                    expected_payload,
                    Some(*actual),
                    hooks,
                );
            }
            Err(_) => {
                return rollback_after_mismatch(
                    trashed_path,
                    origin,
                    expected_payload,
                    None,
                    hooks,
                );
            }
        }
    }
    // Identity-bound retire: a mismatched inode is refused untouched; a match
    // unlinks through the held descriptor and settles the parent.
    use crate::trash::RetireError;
    match (hooks.retire_impl)(info_path, expected_info_bytes) {
        Ok(()) | Err(RetireError::Vanished) => {}
        Err(RetireError::Substituted { detail }) => {
            if restored.copied_across_devices {
                return InverseResult::Conflict(InverseConflict::TrashUndoSettlementUncertain {
                    payload_at: origin.to_path_buf(),
                    twin_at: info_path.to_path_buf(),
                    detail,
                });
            }
            return rollback_after_twin_substitution(
                trashed_path,
                origin,
                expected_payload,
                info_path,
                hooks,
            );
        }
        Err(RetireError::RemovalFailed { detail }) => {
            if restored.copied_across_devices {
                return InverseResult::Conflict(InverseConflict::TrashUndoSettlementUncertain {
                    payload_at: origin.to_path_buf(),
                    twin_at: info_path.to_path_buf(),
                    detail,
                });
            }
            return rollback_after_twin_retire_failure(
                trashed_path,
                origin,
                expected_payload,
                info_path,
                std::io::Error::other(detail),
                hooks,
            );
        }
        Err(RetireError::ParentSyncFailed { detail }) => {
            return InverseResult::Conflict(InverseConflict::TrashUndoSettlementUncertain {
                payload_at: origin.to_path_buf(),
                twin_at: info_path.to_path_buf(),
                detail,
            });
        }
    }
    // Payload parents (source and destination of the reverse
    // rename) must both settle before `Applied`.
    if let Err(e) = (hooks.sync_parent_impl)(origin) {
        return InverseResult::Conflict(InverseConflict::TrashUndoSettlementUncertain {
            payload_at: origin.to_path_buf(),
            twin_at: info_path.to_path_buf(),
            detail: crate::i18n::format(
                "files-origin-parent-sync-failed-e-091c8ae5",
                &[("e", (e).to_string())],
            ),
        });
    }
    if let Err(e) = (hooks.sync_parent_impl)(trashed_path) {
        return InverseResult::Conflict(InverseConflict::TrashUndoSettlementUncertain {
            payload_at: origin.to_path_buf(),
            twin_at: info_path.to_path_buf(),
            detail: crate::i18n::format(
                "files-trash-files-parent-sync-failed-e-278b52e9",
                &[("e", (e).to_string())],
            ),
        });
    }
    InverseResult::Applied
}

// `Applied` requires the payload at `trashed_path` and the twin durably linked
// at `info_path`. Earlier failures roll the payload back to `origin` under
// bind-and-verify; a foreign twin is never overwritten.
fn trash_publish_dispatch(
    origin: &Path,
    trashed_path: &Path,
    info_path: &Path,
    expected: &InodeIdent,
    info_bytes: &[u8],
    hooks: InverseHooks,
) -> InverseResult {
    if let Err(conflict) = verify_identity(origin, expected) {
        return InverseResult::Conflict(conflict);
    }
    (hooks.after_precheck)(origin);
    if let Err(err) = crate::services::rename_reversing(origin, trashed_path) {
        return classify_rename_error(&err, trashed_path);
    }
    (hooks.after_inverse)(origin, trashed_path);
    match InodeIdent::of(trashed_path) {
        Ok(actual) if actual == *expected => {}
        Ok(actual) => {
            return rollback_after_mismatch(origin, trashed_path, expected, Some(actual), hooks);
        }
        Err(_) => {
            return rollback_after_mismatch(origin, trashed_path, expected, None, hooks);
        }
    }
    let publish = (hooks.publish_info_impl)(info_path, info_bytes);
    match publish {
        Ok(()) => {}
        // Pre-publish state intact: roll the payload back and report a retryable
        // reason.
        Err(crate::trash::PublishError::Occupied) => {
            return rollback_payload_after_publish_failure(
                origin,
                trashed_path,
                expected,
                InverseConflict::TrashMetadataPublishOccupied {
                    info_path: info_path.to_path_buf(),
                },
                hooks,
            );
        }
        Err(
            e @ (crate::trash::PublishError::NothingPublished { .. }
            | crate::trash::PublishError::UnpublishedAfterSettlementFailure { .. }
            | crate::trash::PublishError::SubstitutedForeignTwin { .. }),
        ) => {
            return rollback_payload_after_publish_failure(
                origin,
                trashed_path,
                expected,
                InverseConflict::TrashMetadataPublishFailed {
                    info_path: info_path.to_path_buf(),
                    detail: e.to_string(),
                },
                hooks,
            );
        }
        // Twin custody is uncertain: keep the payload and name both sites.
        Err(e @ crate::trash::PublishError::UncertainAfterSettlementFailure { .. }) => {
            return InverseResult::Conflict(InverseConflict::TrashPublishSettlementUncertain {
                payload_at: trashed_path.to_path_buf(),
                twin_at: info_path.to_path_buf(),
                detail: e.to_string(),
            });
        }
    }
    // Payload parents must both settle before `Applied`; the twin
    // parent already settled inside `publish_metadata_twin`.
    if let Err(e) = (hooks.sync_parent_impl)(origin) {
        return InverseResult::Conflict(InverseConflict::TrashPublishSettlementUncertain {
            payload_at: trashed_path.to_path_buf(),
            twin_at: info_path.to_path_buf(),
            detail: crate::i18n::format(
                "files-origin-parent-sync-failed-e-091c8ae5",
                &[("e", (e).to_string())],
            ),
        });
    }
    if let Err(e) = (hooks.sync_parent_impl)(trashed_path) {
        return InverseResult::Conflict(InverseConflict::TrashPublishSettlementUncertain {
            payload_at: trashed_path.to_path_buf(),
            twin_at: info_path.to_path_buf(),
            detail: crate::i18n::format(
                "files-trash-files-parent-sync-failed-e-278b52e9",
                &[("e", (e).to_string())],
            ),
        });
    }
    InverseResult::Applied
}

fn move_dispatch(
    from: &Path,
    to: &Path,
    expected: &InodeIdent,
    hooks: InverseHooks,
) -> InverseResult {
    if let Err(conflict) = verify_identity(from, expected) {
        return InverseResult::Conflict(conflict);
    }
    (hooks.after_precheck)(from);
    match (hooks.same_fs_rename_impl)(from, to) {
        Ok(()) => {
            (hooks.after_inverse)(from, to);
            match InodeIdent::of(to) {
                Ok(actual) if actual == *expected => InverseResult::Applied,
                Ok(actual) => rollback_after_mismatch(from, to, expected, Some(actual), hooks),
                Err(_) => rollback_after_mismatch(from, to, expected, None, hooks),
            }
        }
        Err(err) if crate::services::is_cross_filesystem_error(&err) => copy_back(from, to),
        Err(err) => classify_rename_error(&err.to_string(), to),
    }
}

fn verify_identity(path: &Path, expected: &InodeIdent) -> Result<(), InverseConflict> {
    match InodeIdent::of(path) {
        Ok(actual) if actual == *expected => Ok(()),
        Ok(actual) => Err(InverseConflict::IdentityChanged {
            path: path.to_path_buf(),
            expected: *expected,
            actual: Some(actual),
        }),
        Err(_) => Err(InverseConflict::IdentityChanged {
            path: path.to_path_buf(),
            expected: *expected,
            actual: None,
        }),
    }
}

fn classify_rename_error(err: &str, to: &Path) -> InverseResult {
    let lower = err.to_lowercase();
    if lower.contains("exists") || lower.contains("eexist") {
        InverseResult::Conflict(InverseConflict::DestinationOccupied {
            to: to.to_path_buf(),
        })
    } else if let Some(parent) = to.parent()
        && !parent.is_dir()
    {
        InverseResult::Conflict(InverseConflict::ParentUnavailable {
            parent: parent.to_path_buf(),
        })
    } else {
        InverseResult::Failed(err.to_owned())
    }
}
