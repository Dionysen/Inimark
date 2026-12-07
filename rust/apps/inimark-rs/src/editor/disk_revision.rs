//! 活动文件磁盘指纹与探针分类（对齐 Web `disk-revision.ts`）。
//!
//! 纯函数：不碰 IO / 窗口；watch 与横幅编排另见 `active_file_sync`。

/// 磁盘文件快照，用于识别外部改动。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DiskRevision {
    pub(super) mtime_ms: u64,
    pub(super) size: u64,
    pub(super) fingerprint: u32,
}

/// 对基线 / 已忽略指纹的一次磁盘探针结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DiskProbeResult {
    Unchanged,
    SameContent { revision: DiskRevision },
    /// 用户选择「保留本地」后，watch/获焦路径忽略该指纹。
    Dismissed,
    Modified {
        text: String,
        revision: DiskRevision,
    },
    Deleted,
    Unavailable { message: String },
}

/// 正文指纹（FNV-1a 32-bit），忽略仅 mtime 变化、内容未变的场景。
pub(super) fn fingerprint_content(text: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in text.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

pub(super) fn build_disk_revision(text: &str, mtime_ms: u64, size: u64) -> DiskRevision {
    DiskRevision {
        mtime_ms,
        size,
        fingerprint: fingerprint_content(text),
    }
}

fn meta_matches_revision(revision: &DiskRevision, mtime_ms: u64, size: u64) -> bool {
    revision.mtime_ms == mtime_ms && revision.size == size
}

/// 将磁盘探针对照基线 / 已忽略指纹分类。
///
/// `respect_dismissal`：watch/获焦为 true；保存前探测为 false，避免静默覆盖。
pub(super) fn classify_disk_probe(
    baseline: Option<&DiskRevision>,
    dismissed_fingerprint: Option<u32>,
    exists: bool,
    meta: Option<(u64, u64)>,
    text: Option<&str>,
    error_message: Option<&str>,
    respect_dismissal: bool,
) -> DiskProbeResult {
    if let Some(message) = error_message {
        return DiskProbeResult::Unavailable {
            message: message.to_string(),
        };
    }
    if !exists {
        return DiskProbeResult::Deleted;
    }
    let (Some(baseline), Some((mtime_ms, size)), Some(text)) = (baseline, meta, text) else {
        return DiskProbeResult::Unavailable {
            message: "Missing baseline or disk snapshot.".into(),
        };
    };

    if meta_matches_revision(baseline, mtime_ms, size) {
        return DiskProbeResult::Unchanged;
    }

    let revision = build_disk_revision(text, mtime_ms, size);
    if revision.fingerprint == baseline.fingerprint {
        return DiskProbeResult::SameContent { revision };
    }
    if respect_dismissal
        && dismissed_fingerprint.is_some_and(|fp| revision.fingerprint == fp)
    {
        return DiskProbeResult::Dismissed;
    }
    DiskProbeResult::Modified {
        text: text.to_string(),
        revision,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_stable_for_same_text() {
        assert_eq!(fingerprint_content("hello"), fingerprint_content("hello"));
        assert_ne!(fingerprint_content("hello"), fingerprint_content("hallo"));
    }

    #[test]
    fn unchanged_when_meta_matches() {
        let baseline = build_disk_revision("body", 100, 4);
        let result = classify_disk_probe(
            Some(&baseline),
            None,
            true,
            Some((100, 4)),
            Some("body"),
            None,
            true,
        );
        assert_eq!(result, DiskProbeResult::Unchanged);
    }

    #[test]
    fn same_content_when_mtime_bumped() {
        let baseline = build_disk_revision("body", 100, 4);
        let result = classify_disk_probe(
            Some(&baseline),
            None,
            true,
            Some((200, 4)),
            Some("body"),
            None,
            true,
        );
        match result {
            DiskProbeResult::SameContent { revision } => {
                assert_eq!(revision.fingerprint, baseline.fingerprint);
                assert_eq!(revision.mtime_ms, 200);
            }
            other => panic!("expected same-content, got {other:?}"),
        }
    }

    #[test]
    fn modified_when_content_changes() {
        let baseline = build_disk_revision("old", 100, 3);
        let result = classify_disk_probe(
            Some(&baseline),
            None,
            true,
            Some((150, 3)),
            Some("new"),
            None,
            true,
        );
        match result {
            DiskProbeResult::Modified { text, revision } => {
                assert_eq!(text, "new");
                assert_ne!(revision.fingerprint, baseline.fingerprint);
            }
            other => panic!("expected modified, got {other:?}"),
        }
    }

    #[test]
    fn dismissal_respected_only_when_flag_set() {
        let baseline = build_disk_revision("old", 100, 3);
        let next = build_disk_revision("kept", 150, 4);
        let dismissed = Some(next.fingerprint);

        let watch = classify_disk_probe(
            Some(&baseline),
            dismissed,
            true,
            Some((150, 4)),
            Some("kept"),
            None,
            true,
        );
        assert_eq!(watch, DiskProbeResult::Dismissed);

        let save = classify_disk_probe(
            Some(&baseline),
            dismissed,
            true,
            Some((150, 4)),
            Some("kept"),
            None,
            false,
        );
        assert!(matches!(save, DiskProbeResult::Modified { .. }));
    }

    #[test]
    fn deleted_when_missing() {
        let baseline = build_disk_revision("body", 100, 4);
        let result =
            classify_disk_probe(Some(&baseline), None, false, None, None, None, true);
        assert_eq!(result, DiskProbeResult::Deleted);
    }
}
