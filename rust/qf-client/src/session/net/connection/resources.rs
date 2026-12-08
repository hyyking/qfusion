//! Caller-owned asset and download request state for the connection phases.

use std::collections::BTreeSet;
use std::path::PathBuf;

use qf_content::assets::AssetManager;
use qf_protocol::{ClientId, SessionToken};

use super::super::download::{DownloadError, DownloadProgress, DownloadRequest};
use super::{ConnectionError, ContentError};
use crate::content::LoadedMap;
/// Resources injected by the caller; this type never starts background work.
pub struct ClientResources {
    pub(super) assets: Option<AssetManager>,
    pub(super) preloaded: Option<LoadedMap>,
    pub(super) next_request_id: u64,
    pub(super) outstanding: Option<DownloadRequest>,
    pub(super) download_taken: bool,
    pub(super) progress: Option<(u64, DownloadProgress)>,
    pub(super) completion: Option<(u64, Result<PathBuf, DownloadError>)>,
    pub(super) invalidated_requests: BTreeSet<u64>,
}

impl ClientResources {
    /// Creates resources with a uniquely owned asset manager and optional preloaded map.
    pub fn new(assets: AssetManager, preloaded: Option<LoadedMap>) -> Self {
        Self {
            assets: Some(assets),
            preloaded,
            next_request_id: 1,
            outstanding: None,
            download_taken: false,
            progress: None,
            completion: None,
            invalidated_requests: BTreeSet::new(),
        }
    }

    /// Transfers the single outstanding HTTP request to the runtime worker.
    pub fn take_download_request(&mut self) -> Option<DownloadRequest> {
        if self.download_taken {
            return None;
        }
        let request = self.outstanding.clone();
        self.download_taken = request.is_some();
        request
    }

    /// Records progress for the currently outstanding request only.
    pub fn report_download_progress(
        &mut self,
        request_id: u64,
        progress: DownloadProgress,
    ) -> Result<(), ConnectionError> {
        if self.invalidated_requests.contains(&request_id)
            || self
                .outstanding
                .as_ref()
                .is_none_or(|request| request.request_id != request_id)
            || self.completion.is_some()
        {
            return Err(ConnectionError::Download(DownloadError::InvalidRequest(
                "progress does not match the outstanding request".into(),
            )));
        }
        self.progress = Some((request_id, progress));
        Ok(())
    }

    /// Completes the currently outstanding request exactly once.
    pub fn complete_download(
        &mut self,
        request_id: u64,
        result: Result<PathBuf, DownloadError>,
    ) -> Result<(), ConnectionError> {
        if self.invalidated_requests.contains(&request_id)
            || self
                .outstanding
                .as_ref()
                .is_none_or(|request| request.request_id != request_id)
            || self.completion.is_some()
        {
            return Err(ConnectionError::Download(DownloadError::InvalidRequest(
                "completion does not match the outstanding request".into(),
            )));
        }
        self.completion = Some((request_id, result));
        Ok(())
    }

    pub(super) fn issue_download(
        &mut self,
        base_url: String,
        pak: qf_protocol::PakDescriptor,
        client_id: ClientId,
        token: SessionToken,
        directory: PathBuf,
    ) -> Result<u64, ConnectionError> {
        if self.outstanding.is_some() || self.completion.is_some() {
            return Err(ConnectionError::Content(ContentError::InvalidSpec(
                "another download is still outstanding".into(),
            )));
        }
        let request_id = self.next_request_id;
        self.next_request_id = self.next_request_id.checked_add(1).ok_or_else(|| {
            ConnectionError::Content(ContentError::InvalidSpec(
                "download request id space exhausted".into(),
            ))
        })?;
        self.download_taken = false;
        self.outstanding = Some(DownloadRequest {
            request_id,
            base_url,
            pak,
            client_id,
            token,
            directory,
        });
        self.progress = None;
        Ok(request_id)
    }

    pub(super) fn take_completion(
        &mut self,
        request_id: u64,
    ) -> Option<Result<PathBuf, DownloadError>> {
        if self
            .completion
            .as_ref()
            .is_some_and(|(id, _)| *id == request_id)
        {
            self.progress = None;
            self.outstanding = None;
            self.download_taken = false;
            return self.completion.take().map(|(_, result)| result);
        }
        None
    }

    pub(super) fn invalidate_request(&mut self, request_id: u64) {
        self.invalidated_requests.insert(request_id);
        if self
            .outstanding
            .as_ref()
            .is_some_and(|r| r.request_id == request_id)
        {
            self.outstanding = None;
            self.download_taken = false;
        }
        if self
            .completion
            .as_ref()
            .is_some_and(|(id, _)| *id == request_id)
        {
            self.completion = None;
        }
        self.progress = None;
    }

    pub(super) fn cancel_all(&mut self) {
        if let Some(request) = self.outstanding.as_ref() {
            self.invalidated_requests.insert(request.request_id);
        }
        self.outstanding = None;
        self.completion = None;
        self.progress = None;
        self.download_taken = false;
    }
}
