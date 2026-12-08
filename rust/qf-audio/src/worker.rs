use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::cache::{SoundCache, SoundError, SoundSource, candidate_paths};
use crate::decode::{self, StreamingDecoder};
use crate::mixer::{Buffer, StreamBuffer, StreamWrite, StreamWriter, stream_channel};

const REQUEST_CAPACITY: usize = 256;
const STREAM_REQUEST_CAPACITY: usize = 256;
const STREAM_RING_FRAMES: usize = 16_384;
const STREAM_PREFILL_FRAMES: usize = 4_096;
const STREAM_DECODE_FRAMES: usize = 1_024;
const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(2);

#[derive(Clone)]
pub(crate) struct AssetRequest {
    pub(crate) name: String,
    pub(crate) fallback: Option<String>,
}

pub(crate) enum WorkerRequest {
    OneShot {
        id: u64,
        asset: AssetRequest,
    },
    Stream {
        id: u64,
        asset: AssetRequest,
        looping: bool,
    },
    Preload {
        id: u64,
        assets: Vec<AssetRequest>,
    },
}

pub(crate) struct LoadedBuffer {
    pub(crate) buffer: Arc<Buffer>,
    pub(crate) fallback_used: Option<String>,
}

pub(crate) struct LoadedStream {
    pub(crate) buffer: StreamBuffer,
    pub(crate) fallback_used: Option<String>,
}

pub(crate) enum WorkerResult {
    OneShot {
        id: u64,
        result: Result<LoadedBuffer, SoundError>,
    },
    Stream {
        id: u64,
        result: Result<LoadedStream, SoundError>,
    },
    StreamError {
        id: u64,
        error: SoundError,
    },
    StreamEnded {
        id: u64,
    },
    Preload {
        id: u64,
        loaded: usize,
        reports: Vec<String>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WorkerQueueError {
    Full,
    Stopped,
}

pub(crate) struct AudioWorker {
    requests: Option<SyncSender<WorkerRequest>>,
    streams: Option<SyncSender<ActiveStream>>,
    results: Receiver<WorkerResult>,
    running: Arc<AtomicBool>,
    loader_thread: Option<JoinHandle<()>>,
    stream_thread: Option<JoinHandle<()>>,
}

impl AudioWorker {
    pub(crate) fn new<S: SoundSource + Send + 'static>(source: S) -> io::Result<Self> {
        let (request_sender, request_receiver) = mpsc::sync_channel(REQUEST_CAPACITY);
        let (stream_sender, stream_receiver) = mpsc::sync_channel(STREAM_REQUEST_CAPACITY);
        let (result_sender, result_receiver) = mpsc::channel();
        let running = Arc::new(AtomicBool::new(true));
        let stream_running = Arc::clone(&running);
        let stream_results = result_sender.clone();
        let stream_thread = thread::Builder::new()
            .name("qf-audio-stream".into())
            .spawn(move || {
                pump_streams(stream_receiver, stream_results, stream_running);
            })?;
        let worker_running = Arc::clone(&running);
        let worker_stream_sender = stream_sender.clone();
        let loader_thread =
            thread::Builder::new()
                .name("qf-audio-loader".into())
                .spawn(move || {
                    run(
                        source,
                        request_receiver,
                        worker_stream_sender,
                        result_sender,
                        worker_running,
                    );
                });
        let loader_thread = match loader_thread {
            Ok(thread) => thread,
            Err(error) => {
                running.store(false, Ordering::Release);
                drop(stream_sender);
                let _ = stream_thread.join();
                return Err(error);
            }
        };
        Ok(Self {
            requests: Some(request_sender),
            streams: Some(stream_sender),
            results: result_receiver,
            running,
            loader_thread: Some(loader_thread),
            stream_thread: Some(stream_thread),
        })
    }

    pub(crate) fn request(&self, request: WorkerRequest) -> Result<(), WorkerQueueError> {
        let Some(sender) = self.requests.as_ref() else {
            return Err(WorkerQueueError::Stopped);
        };
        match sender.try_send(request) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err(WorkerQueueError::Full),
            Err(TrySendError::Disconnected(_)) => Err(WorkerQueueError::Stopped),
        }
    }

    pub(crate) fn poll(&self) -> impl Iterator<Item = WorkerResult> + '_ {
        self.results.try_iter()
    }
}

impl Drop for AudioWorker {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        self.requests.take();
        self.streams.take();
        if let Some(thread) = self.loader_thread.take()
            && thread.join().is_err()
        {
            tracing::error!("audio loading worker panicked");
        }
        if let Some(thread) = self.stream_thread.take()
            && thread.join().is_err()
        {
            tracing::error!("audio streaming worker panicked");
        }
    }
}

struct ActiveStream {
    id: u64,
    decoder: StreamingDecoder,
    writer: StreamWriter,
    channels: u16,
    looping: bool,
    path: String,
    pending: Vec<f32>,
    pending_frame: usize,
    decoded_any: bool,
    finished: bool,
    finish_sent: bool,
}

impl ActiveStream {
    fn new(
        id: u64,
        decoder: StreamingDecoder,
        writer: StreamWriter,
        looping: bool,
        path: String,
    ) -> Self {
        let format = decoder.format();
        Self {
            id,
            decoder,
            writer,
            channels: format.channels,
            looping,
            path,
            pending: Vec::new(),
            pending_frame: 0,
            decoded_any: false,
            finished: false,
            finish_sent: false,
        }
    }
}

struct PendingPreload {
    id: u64,
    assets: VecDeque<AssetRequest>,
    loaded: usize,
    reports: Vec<String>,
}

enum PumpResult {
    Progress(usize),
    Finished(usize),
    Abandoned,
}

fn run<S: SoundSource>(
    source: S,
    requests: Receiver<WorkerRequest>,
    streams: SyncSender<ActiveStream>,
    results: mpsc::Sender<WorkerResult>,
    running: Arc<AtomicBool>,
) {
    let mut cache = SoundCache::new(source);
    let mut preloads = VecDeque::<PendingPreload>::new();

    while running.load(Ordering::Acquire) {
        match requests.recv_timeout(WORKER_POLL_INTERVAL) {
            Ok(WorkerRequest::OneShot { id, asset }) => {
                let result = load_buffer(&mut cache, &asset);
                if results.send(WorkerResult::OneShot { id, result }).is_err() {
                    return;
                }
            }
            Ok(WorkerRequest::Stream { id, asset, looping }) => {
                let result = start_stream(&cache, id, &asset, looping);
                match result {
                    Ok((stream, buffer, fallback_used)) => {
                        let finished = stream.finish_sent;
                        if results
                            .send(WorkerResult::Stream {
                                id,
                                result: Ok(LoadedStream {
                                    buffer,
                                    fallback_used,
                                }),
                            })
                            .is_err()
                        {
                            return;
                        }
                        if finished {
                            if results.send(WorkerResult::StreamEnded { id }).is_err() {
                                return;
                            }
                        } else {
                            match streams.try_send(stream) {
                                Ok(()) => {}
                                Err(TrySendError::Full(stream))
                                | Err(TrySendError::Disconnected(stream)) => {
                                    let error = SoundError::Decode {
                                        path: stream.path.clone(),
                                        error: decode::DecodeError::Corrupt(
                                            "streaming worker is unavailable".into(),
                                        ),
                                    };
                                    if results
                                        .send(WorkerResult::StreamError { id, error })
                                        .is_err()
                                    {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    Err(error) => {
                        if results
                            .send(WorkerResult::Stream {
                                id,
                                result: Err(error),
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }
            Ok(WorkerRequest::Preload { id, assets }) => {
                preloads.push_back(PendingPreload {
                    id,
                    assets: assets.into(),
                    loaded: 0,
                    reports: Vec::new(),
                });
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        if !running.load(Ordering::Acquire) {
            break;
        }

        if let Some(preload) = preloads.front_mut()
            && let Some(asset) = preload.assets.pop_front()
        {
            match load_buffer(&mut cache, &asset) {
                Ok(loaded) => {
                    preload.loaded += 1;
                    if let Some(fallback) = loaded.fallback_used {
                        preload
                            .reports
                            .push(format!("'{}' is missing; using '{fallback}'", asset.name));
                    }
                }
                Err(error) => preload.reports.push(error.to_string()),
            }
        }
        if preloads
            .front()
            .is_some_and(|preload| preload.assets.is_empty())
        {
            let preload = preloads.pop_front().expect("front preload exists");
            if results
                .send(WorkerResult::Preload {
                    id: preload.id,
                    loaded: preload.loaded,
                    reports: preload.reports,
                })
                .is_err()
            {
                return;
            }
        }
    }
}

fn pump_streams(
    requests: Receiver<ActiveStream>,
    results: mpsc::Sender<WorkerResult>,
    running: Arc<AtomicBool>,
) {
    let mut streams = HashMap::<u64, ActiveStream>::new();
    while running.load(Ordering::Acquire) {
        match requests.recv_timeout(WORKER_POLL_INTERVAL) {
            Ok(stream) => {
                streams.insert(stream.id, stream);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if !running.load(Ordering::Acquire) {
            break;
        }

        let mut finished = Vec::new();
        for (&id, stream) in &mut streams {
            match pump_stream(stream, STREAM_DECODE_FRAMES) {
                Ok(PumpResult::Progress(_)) => {}
                Ok(PumpResult::Finished(_)) | Ok(PumpResult::Abandoned) => {
                    if results.send(WorkerResult::StreamEnded { id }).is_err() {
                        return;
                    }
                    finished.push(id);
                }
                Err(error) => {
                    if results
                        .send(WorkerResult::StreamError { id, error })
                        .is_err()
                    {
                        return;
                    }
                    finished.push(id);
                }
            }
        }
        for id in finished {
            streams.remove(&id);
        }
    }
}

fn load_buffer<S: SoundSource>(
    cache: &mut SoundCache<S>,
    asset: &AssetRequest,
) -> Result<LoadedBuffer, SoundError> {
    match cache.get(&asset.name) {
        Ok(buffer) => Ok(LoadedBuffer {
            buffer,
            fallback_used: None,
        }),
        Err(SoundError::NotFound { .. }) if asset.fallback.is_some() => {
            let fallback = asset.fallback.as_deref().expect("fallback was checked");
            let buffer = cache.get(fallback)?;
            Ok(LoadedBuffer {
                buffer,
                fallback_used: Some(fallback.to_string()),
            })
        }
        Err(error) => Err(error),
    }
}

fn read_stream<S: SoundSource>(
    source: &S,
    name: &str,
) -> Result<(String, StreamingDecoder), SoundError> {
    let tried = candidate_paths(name);
    for path in &tried {
        let Some(data) = source.read(path) else {
            continue;
        };
        let decoder = StreamingDecoder::new(data).map_err(|error| SoundError::Decode {
            path: path.clone(),
            error,
        })?;
        return Ok((path.clone(), decoder));
    }
    Err(SoundError::NotFound {
        name: name.to_string(),
        tried,
    })
}

fn start_stream<S: SoundSource>(
    cache: &SoundCache<S>,
    id: u64,
    asset: &AssetRequest,
    looping: bool,
) -> Result<(ActiveStream, StreamBuffer, Option<String>), SoundError> {
    let (path, decoder, fallback_used) = match read_stream(cache.source(), &asset.name) {
        Ok((path, decoder)) => (path, decoder, None),
        Err(SoundError::NotFound { .. }) if asset.fallback.is_some() => {
            let fallback = asset.fallback.as_deref().expect("fallback was checked");
            let (path, decoder) = read_stream(cache.source(), fallback)?;
            (path, decoder, Some(fallback.to_string()))
        }
        Err(error) => return Err(error),
    };
    let format = decoder.format();
    if format.sample_rate == 0 || !(1..=2).contains(&format.channels) {
        return Err(SoundError::Decode {
            path,
            error: decode::DecodeError::Unsupported(format!(
                "{} channels at {} Hz",
                format.channels, format.sample_rate
            )),
        });
    }
    let (writer, buffer) = stream_channel(format.sample_rate, format.channels, STREAM_RING_FRAMES);
    let mut stream = ActiveStream::new(id, decoder, writer, looping, path);
    let mut prefilled = 0;
    while prefilled < STREAM_PREFILL_FRAMES && !stream.finish_sent {
        match pump_stream(&mut stream, STREAM_DECODE_FRAMES)? {
            PumpResult::Progress(frames) | PumpResult::Finished(frames) => {
                prefilled += frames;
                if frames == 0 && !stream.finish_sent {
                    return Err(SoundError::Decode {
                        path: stream.path.clone(),
                        error: decode::DecodeError::Corrupt(
                            "stream decoder made no progress".into(),
                        ),
                    });
                }
            }
            PumpResult::Abandoned => {
                return Err(SoundError::Decode {
                    path: stream.path.clone(),
                    error: decode::DecodeError::Corrupt("stream consumer disappeared".into()),
                });
            }
        }
    }
    if prefilled == 0 {
        return Err(SoundError::Decode {
            path: stream.path.clone(),
            error: decode::DecodeError::Corrupt("empty audio stream".into()),
        });
    }
    Ok((stream, buffer, fallback_used))
}

fn pump_stream(stream: &mut ActiveStream, max_frames: usize) -> Result<PumpResult, SoundError> {
    let mut pushed = 0;
    while pushed < max_frames.max(1) {
        if stream.pending_frame < stream.pending.len() / usize::from(stream.channels) {
            let channels = usize::from(stream.channels);
            let offset = stream.pending_frame * channels;
            let left = stream.pending[offset];
            let right = if channels == 1 {
                left
            } else {
                stream.pending[offset + 1]
            };
            match stream.writer.push_frame(left, right) {
                StreamWrite::Written => {
                    stream.pending_frame += 1;
                    stream.decoded_any = true;
                    pushed += 1;
                }
                StreamWrite::Full => return Ok(PumpResult::Progress(pushed)),
                StreamWrite::Abandoned => return Ok(PumpResult::Abandoned),
            }
            continue;
        }
        stream.pending.clear();
        stream.pending_frame = 0;

        if stream.finished {
            if stream.finish_sent {
                return Ok(PumpResult::Finished(pushed));
            }
            match stream.writer.finish() {
                StreamWrite::Written => {
                    stream.finish_sent = true;
                    return Ok(PumpResult::Finished(pushed));
                }
                StreamWrite::Full => return Ok(PumpResult::Progress(pushed)),
                StreamWrite::Abandoned => return Ok(PumpResult::Abandoned),
            }
        }

        match stream.decoder.read_chunk(STREAM_DECODE_FRAMES) {
            Ok(Some(samples)) if !samples.is_empty() => stream.pending = samples,
            Ok(Some(_)) => continue,
            Ok(None) if stream.looping => {
                if !stream.decoded_any {
                    return Err(SoundError::Decode {
                        path: stream.path.clone(),
                        error: decode::DecodeError::Corrupt("empty looping audio stream".into()),
                    });
                }
                stream
                    .decoder
                    .rewind()
                    .map_err(|error| SoundError::Decode {
                        path: stream.path.clone(),
                        error,
                    })?;
            }
            Ok(None) => stream.finished = true,
            Err(error) => {
                return Err(SoundError::Decode {
                    path: stream.path.clone(),
                    error,
                });
            }
        }
    }
    Ok(PumpResult::Progress(pushed))
}
