//! The render source is exclusively VAD\Process_Loopback for one verified PID.
//! Never initialize a render endpoint if the private activation fails.
use super::tracks::{RATE, SILENCE, Tracks};
use std::{
    mem::ManuallyDrop,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Media::Audio::*,
        System::{
            Com::{BLOB, CLSCTX_ALL, CoCreateInstance, StructuredStorage::*},
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Variant::VT_BLOB,
        },
    },
    core::{HRESULT, Interface, Ref, implement},
};

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Completion(mpsc::SyncSender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
    fn ActivateCompleted(
        &self,
        _: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}

fn loopback(pid: u32, stop: &AtomicBool) -> Result<IAudioClient, ()> {
    if pid == 0 || pid == std::process::id() || stop.load(Ordering::Acquire) {
        return Err(());
    }
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let variant = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: (&raw mut params).cast(),
                    },
                },
                ..Default::default()
            }),
        },
    };
    let (tx, rx) = mpsc::sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = Completion(tx).into();
    // SAFETY: ActivateAudioInterfaceAsync copies the tagged input blob. A late
    // callback owns a sender only and can neither start a stream nor write audio.
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&variant),
            &handler,
        )
    }
    .map_err(|_| ())?;
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
            return Err(());
        }
        match rx.recv_timeout(Duration::from_millis(30)) {
            Ok(()) => break,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(()),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
        }
    }
    let mut status = HRESULT::default();
    let mut result = None;
    // SAFETY: Activation is complete and both outputs live until the query finishes.
    unsafe { operation.GetActivateResult(&mut status, &mut result) }.map_err(|_| ())?;
    status.ok().map_err(|_| ())?;
    result.ok_or(())?.cast().map_err(|_| ())
}

fn microphone() -> windows::core::Result<IAudioClient> {
    // SAFETY: The calling MTA owns the microphone capture endpoint and its interfaces.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let endpoint = devices.GetDefaultAudioEndpoint(eCapture, eCommunications)?;
        let audio: IAudioClient = endpoint.Activate(CLSCTX_ALL, None)?;
        let client: IAudioClient2 = audio.cast()?;
        let properties = AudioClientProperties {
            cbSize: size_of::<AudioClientProperties>() as u32,
            eCategory: AudioCategory_Communications,
            ..Default::default()
        };
        client.SetClientProperties(&properties)?;
        Ok(audio)
    }
}

struct Stream {
    capture: IAudioCaptureClient,
    client: IAudioClient,
    running: bool,
}

impl Stream {
    fn new(client: IAudioClient, mic: bool) -> windows::core::Result<Self> {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: 2 * RATE as u32,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut flags =
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if !mic {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        // SAFETY: Shared mode, valid PCM structure and 200 ms capture buffer.
        let capture = unsafe {
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?;
            client.GetService::<IAudioCaptureClient>()?
        };
        Ok(Self {
            capture,
            client,
            running: false,
        })
    }

    fn start(&mut self) -> Result<(), ()> {
        // SAFETY: The initialized stream is exclusively controlled by the recording thread.
        unsafe { self.client.Start() }.map_err(|_| ())?;
        self.running = true;
        Ok(())
    }

    fn drain(&self, clock: &Clock, mic: bool, tracks: &Tracks) -> Result<bool, ()> {
        let read = || {
            let mut ptr = std::ptr::null_mut();
            let (mut frames, mut flags, mut stamp) = (0, 0, 0);
            // SAFETY: All outputs are local. GetBuffer and ReleaseBuffer run on
            // the same thread. No borrowed packet survives release.
            unsafe {
                if self.capture.GetNextPacketSize().map_err(|_| ())? == 0 {
                    return Ok(None);
                }
                self.capture
                    .GetBuffer(&mut ptr, &mut frames, &mut flags, None, Some(&mut stamp))
                    .map_err(|_| ())?;
            }
            let result = (|| {
                if frames == 0 || frames > RATE as u32 {
                    return Err(());
                }
                let length = frames as usize * 2;
                let bytes = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    &SILENCE[..length]
                } else {
                    if ptr.is_null() {
                        return Err(());
                    }
                    // SAFETY: This is a non-silent locked mono 16-bit packet of the stated frame count.
                    unsafe { std::slice::from_raw_parts(ptr, length) }
                };
                Ok(bytes.to_vec())
            })();
            // SAFETY: Release the packet before timestamp handling or enqueue.
            unsafe { self.capture.ReleaseBuffer(frames) }.map_err(|_| ())?;
            let bytes = result?;
            let now = clock.now()?;
            Ok(Some(Captured {
                bytes,
                at: position(clock.origin, now, stamp, flags),
                arrival: (now - clock.origin) / TICKS,
            }))
        };
        drain_packets(read, |at, bytes| tracks.packet(mic, at, bytes))
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if self.running {
            // SAFETY: Only paired with one successful Start on this stream.
            let _ = unsafe { self.client.Stop() };
        }
    }
}

pub(super) struct Inputs {
    call: Stream,
    mic: Stream,
    clock: Clock,
    last_mic: Instant,
}

impl Inputs {
    pub(super) fn prepare(pid: u32, stop: &AtomicBool) -> Result<Self, ()> {
        let call = Stream::new(loopback(pid, stop)?, false).map_err(|_| ())?;
        if stop.load(Ordering::Acquire) {
            return Err(());
        }
        let mic = Stream::new(microphone().map_err(|_| ())?, true).map_err(|_| ())?;
        Ok(Self {
            call,
            mic,
            clock: Clock::new()?,
            last_mic: Instant::now(),
        })
    }

    pub(super) fn start(&mut self, stop: &AtomicBool) -> Result<Instant, ()> {
        self.clock.origin = self.clock.now()?;
        self.last_mic = Instant::now();
        if stop.load(Ordering::Acquire) {
            return Err(());
        }
        self.call.start()?;
        if stop.load(Ordering::Acquire) {
            return Err(());
        }
        self.mic.start()?;
        Ok(self.last_mic)
    }

    pub(super) fn poll(&mut self, tracks: &Tracks) -> Result<(), ()> {
        if self.last_mic.elapsed() > Duration::from_secs(10) {
            return Err(());
        }
        if self.mic.drain(&self.clock, true, tracks)? {
            self.last_mic = Instant::now();
        }
        self.call.drain(&self.clock, false, tracks)?;
        Ok(())
    }

    pub(super) fn elapsed_frames(&self, started: Instant) -> i64 {
        let duration = started
            .elapsed()
            .min(self.last_mic.duration_since(started) + Duration::from_secs(1));
        (duration.as_micros() * RATE as u128 / 1_000_000) as i64
    }
}

struct Clock {
    origin: i64,
    frequency: i64,
}
impl Clock {
    fn new() -> Result<Self, ()> {
        let mut frequency = 0;
        // SAFETY: The OS writes a single local 64-bit count.
        unsafe { QueryPerformanceFrequency(&mut frequency) }.map_err(|_| ())?;
        if frequency <= 0 {
            return Err(());
        }
        Ok(Self {
            origin: 0,
            frequency,
        })
    }

    fn now(&self) -> Result<i64, ()> {
        let mut qpc = 0;
        // SAFETY: The OS writes a single local 64-bit count.
        unsafe { QueryPerformanceCounter(&mut qpc) }.map_err(|_| ())?;
        Ok(((qpc as i128 * 10_000_000) / self.frequency as i128) as i64)
    }
}

// WASAPI stamps each packet's first frame in 100 ns units of the performance counter.
const TICKS: i64 = 10_000_000 / RATE;

fn position(origin: i64, now: i64, stamp: u64, flags: u32) -> Option<i64> {
    let stamp = stamp as i64;
    if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0
        || stamp <= 0
        || stamp > now
        || stamp < now - 20_000_000
    {
        None
    } else {
        Some((stamp - origin) / TICKS)
    }
}

struct Captured {
    bytes: Vec<u8>,
    at: Option<i64>,
    arrival: i64,
}

fn drain_packets(
    mut read: impl FnMut() -> Result<Option<Captured>, ()>,
    mut send: impl FnMut(i64, Vec<u8>) -> Result<(), ()>,
) -> Result<bool, ()> {
    let mut unstamped = Vec::new();
    let mut end = 0;
    let mut received = Ok(false);
    // Bound each pass so one source cannot starve stop checks or the other source.
    for _ in 0..64 {
        let packet = match read() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(()) => {
                // An unplug can end the drain before a reliable stamp arrives.
                // Flush accepted audio using its last arrival before reporting it.
                received = Err(());
                break;
            }
        };
        if let Some(at) = packet.at {
            backfill(&mut unstamped, at, &mut send)?;
            send(at, packet.bytes)?;
        } else {
            end = packet.arrival;
            unstamped.push(packet.bytes);
        }
        received = Ok(true);
    }
    backfill(&mut unstamped, end, send)?;
    received
}

// A single drain can receive several packets at the same instant. Place a
// consecutive run of missing timestamps immediately before the next reliable
// packet, or before arrival at the end of this drain. Dating each packet by
// arrival alone would make the WAV writer discard later packets as overlaps.
fn backfill(
    packets: &mut Vec<Vec<u8>>,
    end: i64,
    mut send: impl FnMut(i64, Vec<u8>) -> Result<(), ()>,
) -> Result<(), ()> {
    let mut at = end - packets.iter().map(|p| (p.len() / 2) as i64).sum::<i64>();
    for bytes in packets.drain(..) {
        let frames = (bytes.len() / 2) as i64;
        send(at, bytes)?;
        at += frames;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aligns_packets_and_marks_faulty_timestamps_for_backfill() {
        let origin = 50_000_000;
        let now = origin + 1_000_000;
        assert_eq!(position(origin, now, origin as u64 + 625, 0), Some(1));
        assert_eq!(position(origin, now, origin as u64 - 625, 0), Some(-1));
        for stamp in [0, 1, now as u64 + 1, u64::MAX] {
            assert_eq!(position(origin, now, stamp, 0), None);
        }
        assert_eq!(position(origin, now, origin as u64, 4), None);
    }

    #[test]
    fn interrupted_drain_preserves_unstamped_audio_without_replaying_packets() {
        let packet = |sample, at| {
            Ok(Some(Captured {
                bytes: vec![sample; 320],
                at,
                arrival: 1600,
            }))
        };
        let mut source = [
            packet(1, None),
            packet(2, Some(1120)),
            packet(3, None),
            packet(4, None),
            Err(()),
        ]
        .into_iter();
        let mut sent = Vec::new();
        let result = drain_packets(
            || source.next().unwrap(),
            |at, bytes| {
                sent.push((at, bytes));
                Ok(())
            },
        );
        assert_eq!(result, Err(()));
        assert_eq!(
            sent,
            [
                (960, vec![1; 320]),
                (1120, vec![2; 320]),
                (1280, vec![3; 320]),
                (1440, vec![4; 320]),
            ]
        );
    }

    #[test]
    fn unstamped_backlog_preserves_every_frame_in_capture_order() {
        let mut pending = vec![
            vec![1; 320],
            vec![2; 160],
            vec![3; 320],
            vec![4; 480],
            vec![5; 320],
        ];
        let mut sent = Vec::new();
        backfill(&mut pending, 1600, |at, bytes| {
            sent.push((at, bytes.len() / 2, bytes[0]));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            sent,
            [
                (800, 160, 1),
                (960, 80, 2),
                (1040, 160, 3),
                (1200, 240, 4),
                (1440, 160, 5),
            ]
        );
        assert!(pending.is_empty());
        pending.push(vec![6; 320]);
        assert!(backfill(&mut pending, 1760, |_, _| Err(())).is_err());
    }
}
