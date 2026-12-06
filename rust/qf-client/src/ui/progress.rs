use crate::session::{ConnectionUiStatus, LaunchProgress};

pub(crate) struct ProgressView {
    pub title: String,
    pub detail: String,
    pub completed: usize,
    pub total: usize,
    pub download_fraction: Option<f32>,
    pub download_label: Option<String>,
    pub error: bool,
}

impl ProgressView {
    pub fn new(
        local: bool,
        launch: &LaunchProgress,
        status: &ConnectionUiStatus,
        previous: usize,
    ) -> Self {
        let total = if local { 5 } else { 4 };
        let connecting = if local { 2 } else { 1 };
        let loading = connecting + 1;
        let waiting = total - 1;
        let (title, detail, step, download_fraction, download_label, error) = match status {
            ConnectionUiStatus::Disconnected => {
                let step = match launch {
                    LaunchProgress::Preparing
                    | LaunchProgress::LoadingMap
                    | LaunchProgress::MountingContent
                    | LaunchProgress::ResolvingServer => 0,
                    LaunchProgress::StartingLocalServer => 1,
                    LaunchProgress::Connecting | LaunchProgress::Ready => connecting,
                    LaunchProgress::Cancelled | LaunchProgress::Failed(_) => previous,
                };
                (
                    "PREPARING GAME".into(),
                    launch.detail(),
                    step,
                    None,
                    None,
                    false,
                )
            }
            ConnectionUiStatus::Connecting { addr } => (
                "CONNECTING".into(),
                format!("Waiting for {addr}"),
                connecting,
                None,
                None,
                false,
            ),
            ConnectionUiStatus::Downloading {
                pak_name,
                bytes_done,
                bytes_total,
                ..
            } => {
                let fraction = (*bytes_total > 0)
                    .then(|| ((*bytes_done).min(*bytes_total) as f64 / *bytes_total as f64) as f32);
                let label = match fraction {
                    Some(_) => {
                        let percent = u128::from((*bytes_done).min(*bytes_total)) * 100
                            / u128::from(*bytes_total);
                        format!("{percent}%  {bytes_done} / {bytes_total} BYTES")
                    }
                    None => format!("{bytes_done} BYTES  (TOTAL UNKNOWN)"),
                };
                (
                    "DOWNLOADING CONTENT".into(),
                    pak_name.clone(),
                    loading,
                    fraction,
                    Some(label),
                    false,
                )
            }
            ConnectionUiStatus::Loading { map_name } => (
                "LOADING MAP".into(),
                format!("Verifying {map_name} and its assets"),
                loading,
                None,
                None,
                false,
            ),
            ConnectionUiStatus::WaitingForSnapshot { map_name } => (
                "SYNCHRONIZING".into(),
                format!("Waiting for the first snapshot of {map_name}"),
                waiting,
                None,
                None,
                false,
            ),
            ConnectionUiStatus::Active => {
                ("CONNECTED".into(), String::new(), total, None, None, false)
            }
            ConnectionUiStatus::Error(message) => (
                "CONNECTION ERROR".into(),
                message.clone(),
                previous,
                None,
                None,
                true,
            ),
        };
        Self {
            title,
            detail,
            completed: previous.max(step).min(total),
            total,
            download_fraction,
            download_label,
            error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_progress_advances_by_real_stages_and_not_per_pack() {
        let first = ProgressView::new(
            true,
            &LaunchProgress::StartingLocalServer,
            &ConnectionUiStatus::Disconnected,
            0,
        );
        assert_eq!((first.completed, first.total), (1, 5));
        let download = |done, total| ConnectionUiStatus::Downloading {
            pak_name: "one.pk3".into(),
            bytes_done: done,
            bytes_total: total,
            pak_index: 1,
            pak_count: 2,
        };
        let first_pack = ProgressView::new(true, &LaunchProgress::Ready, &download(75, 100), 2);
        assert_eq!(first_pack.completed, 3);
        assert_eq!(first_pack.download_fraction, Some(0.75));
        assert_eq!(
            first_pack.download_label.as_deref(),
            Some("75%  75 / 100 BYTES")
        );
        let almost_done =
            ProgressView::new(true, &LaunchProgress::Ready, &download(9_999, 10_000), 3);
        assert_eq!(
            almost_done.download_label.as_deref(),
            Some("99%  9999 / 10000 BYTES")
        );
        let next_pack = ProgressView::new(
            true,
            &LaunchProgress::Ready,
            &download(0, 0),
            first_pack.completed,
        );
        assert_eq!(next_pack.completed, 3);
        assert_eq!(next_pack.download_fraction, None);
        let waiting = ProgressView::new(
            true,
            &LaunchProgress::Ready,
            &ConnectionUiStatus::WaitingForSnapshot {
                map_name: "arena".into(),
            },
            next_pack.completed,
        );
        assert_eq!(waiting.completed, 4);
    }

    #[test]
    fn remote_failure_preserves_completed_milestones() {
        let error = ProgressView::new(
            false,
            &LaunchProgress::Ready,
            &ConnectionUiStatus::Error("bad password".into()),
            2,
        );
        assert!(error.error);
        assert_eq!((error.completed, error.total), (2, 4));
        assert_eq!(error.detail, "bad password");
    }
}
