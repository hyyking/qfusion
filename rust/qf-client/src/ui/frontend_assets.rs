use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use qf_content::assets::AssetManager;

pub(crate) struct FrontendAssetsWorker {
    directories: Vec<PathBuf>,
    result: Receiver<AssetManager>,
}

impl FrontendAssetsWorker {
    pub fn start(directories: Vec<PathBuf>) -> Result<Self, String> {
        Self::start_with(directories, |directories| {
            crate::content::load_content(directories, None)
        })
    }

    fn start_with(
        directories: Vec<PathBuf>,
        load: impl FnOnce(&[PathBuf]) -> AssetManager + Send + 'static,
    ) -> Result<Self, String> {
        let (sender, result) = mpsc::sync_channel(1);
        let worker_directories = directories.clone();
        thread::Builder::new()
            .name("qf-client-frontend-assets".into())
            .spawn(move || {
                let assets = load(&worker_directories);
                let _ = sender.send(assets);
            })
            .map_err(|error| format!("Cannot start frontend content load: {error}"))?;
        Ok(Self {
            directories,
            result,
        })
    }

    pub fn directories(&self) -> &[PathBuf] {
        &self.directories
    }

    pub fn try_take(&self) -> Option<Result<AssetManager, String>> {
        match self.result.try_recv() {
            Ok(assets) => Some(Ok(assets)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("Frontend asset loader terminated unexpectedly".into()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn loading_assets_does_not_block_the_caller() {
        let (started_tx, started_rx) = mpsc::sync_channel(1);
        let (resume_tx, resume_rx) = mpsc::sync_channel(1);
        let worker = FrontendAssetsWorker::start_with(Vec::new(), move |_| {
            started_tx.send(()).unwrap();
            resume_rx.recv().unwrap();
            AssetManager::new()
        })
        .unwrap();

        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(worker.try_take().is_none());
        resume_tx.send(()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        let assets = loop {
            if let Some(result) = worker.try_take() {
                break result.unwrap();
            }
            assert!(Instant::now() < deadline, "asset worker did not finish");
            thread::yield_now();
        };
        assert!(assets.list("models/players/").is_empty());
    }
}
