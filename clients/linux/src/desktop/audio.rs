//! One pipe per press. Closing the receiver also invalidates late callbacks.
//! The brain owns speech detection, transcription, local fallback and limits.
#[cfg(any(feature = "pipewire", test))]
use std::sync::mpsc::SyncSender;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Key release must reach PipeWire even while the session thread waits for a
/// screen frame. A press already released by the time it is handled never opens.
#[derive(Clone, Default)]
pub struct Gate(Arc<Mutex<Switch>>);

#[derive(Default)]
struct Switch {
    stalled: bool,
    cancelled: Option<Instant>,
    released: [Option<Instant>; 2],
    #[cfg(feature = "pipewire")]
    active: Option<(bool, pipewire::channel::Sender<()>)>,
}

impl Gate {
    #[cfg(feature = "pipewire")]
    pub fn stall(&self) {
        self.0.lock().unwrap().stalled = true;
    }

    pub fn check(&self) -> Result<(), &'static str> {
        if self.0.lock().unwrap().stalled {
            Err("Microphone did not stop. Closing Freefall’s desktop session.")
        } else {
            Ok(())
        }
    }

    pub fn cancel(&self) {
        self.0.lock().unwrap().cancelled = Some(Instant::now());
        self.release(true);
        self.release(false);
    }

    pub fn cancelled(&self, pressed: Instant) -> bool {
        self.0.lock().unwrap().cancelled.is_some_and(|at| at >= pressed)
    }

    pub fn release(&self, live: bool) {
        let mut switch = self.0.lock().unwrap();
        switch.released[live as usize] = Some(Instant::now());
        #[cfg(feature = "pipewire")]
        if let Some((mode, stop)) = &switch.active
            && *mode == live
        {
            let _ = stop.send(());
        }
    }

    pub fn released(&self, live: bool, pressed: Instant) -> bool {
        self.0.lock().unwrap().released[live as usize].is_some_and(|at| at >= pressed)
    }
}

#[cfg(any(feature = "pipewire", test))]
const CHUNK: usize = 24_000 * 2 * 40 / 1000;
pub(super) const UNAVAILABLE: &str = "Microphone unavailable";

pub struct Recording {
    pub live: bool,
    stop: Option<Box<dyn FnOnce() -> bool>>,
    pcm: Receiver<Vec<u8>>,
    last: Instant,
    warned: bool,
}

#[derive(Debug, PartialEq)]
pub enum Health {
    Healthy,
    Warn,
    Stop,
    Failed,
}

impl Recording {
    pub fn start(
        live: bool,
        device: Option<&str>,
        fake: bool,
        gate: &Gate,
        pressed: Instant,
    ) -> Result<Self, &'static str> {
        // Bounded backpressure even if a screen grab or a socket write stalls.
        let (tx, pcm) = sync_channel(64);
        #[allow(unused_mut)]
        let mut recording = Self {
            live,
            stop: None,
            pcm,
            last: Instant::now(),
            warned: false,
        };
        if fake {
            if matches!(device, Some("fixture:missing" | "fixture:denied")) {
                return Err(UNAVAILABLE);
            }
            let lose = device == Some("fixture:lost");
            let stall = device == Some("fixture:stalled");
            std::thread::Builder::new()
                .spawn(move || {
                    let tone: Vec<u8> = (0..960)
                        .flat_map(|i| if i % 48 < 24 { 8192i16 } else { -8192i16 }.to_le_bytes())
                        .collect();
                    for i in 0.. {
                        if stall && i == 5 {
                            // Keep the channel connected past the microphone timeout.
                            std::thread::sleep(Duration::from_secs(16));
                            break;
                        }
                        if (lose && i == 5) || tx.send(tone.clone()).is_err() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(40));
                    }
                })
                .map_err(|_| UNAVAILABLE)?;
        } else {
            #[cfg(feature = "pipewire")]
            {
                let mut switch = gate.0.lock().unwrap();
                if switch.stalled || switch.released[live as usize].is_some_and(|at| at >= pressed) {
                    return Err(UNAVAILABLE);
                }
                let (stop, rx) = pipewire::channel::channel();
                switch.active = Some((live, stop.clone()));
                recording.stop = Some(super::microphone::start(device, tx, stop, rx, gate.clone())?);
            }
            #[cfg(not(feature = "pipewire"))]
            {
                let _ = (device, gate, pressed);
                return Err(UNAVAILABLE);
            }
        }
        Ok(recording)
    }

    pub fn read(&mut self, mut send: impl FnMut(&[u8]) -> Result<(), String>) -> Result<Health, String> {
        for _ in 0..25 {
            match self.pcm.try_recv() {
                Ok(pcm) => {
                    self.last = Instant::now();
                    self.warned = false;
                    send(&pcm)?;
                }
                Err(TryRecvError::Disconnected) => return Ok(Health::Failed),
                Err(TryRecvError::Empty) => break,
            }
        }
        Ok(self.health(self.last.elapsed()))
    }

    fn health(&mut self, elapsed: Duration) -> Health {
        if elapsed >= Duration::from_secs(12) {
            Health::Stop
        } else if elapsed >= Duration::from_secs(2) && !self.warned {
            self.warned = true;
            Health::Warn
        } else {
            Health::Healthy
        }
    }

    fn close(&mut self) -> bool {
        self.stop.take().is_none_or(|stop| stop())
    }

    /// Only an ordinary key-up submits the final partial chunk.
    pub fn finish(mut self, mut send: impl FnMut(&[u8]) -> Result<(), String>) -> Result<bool, String> {
        if self.stop.is_some() {
            if !self.close() {
                return Ok(false);
            }
            while let Ok(pcm) = self.pcm.recv_timeout(Duration::from_millis(50)) {
                send(&pcm)?;
            }
        }
        Ok(true)
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(any(feature = "pipewire", test))]
#[derive(Default)]
pub(super) struct Chunker(Vec<u8>);
#[cfg(any(feature = "pipewire", test))]
impl Chunker {
    pub fn push(&mut self, mut bytes: &[u8], tx: &SyncSender<Vec<u8>>) -> bool {
        while !bytes.is_empty() {
            let n = bytes.len().min(CHUNK - self.0.len());
            self.0.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            if self.0.len() == CHUNK && tx.try_send(std::mem::take(&mut self.0)).is_err() {
                return false;
            }
        }
        true
    }
    pub fn flush(&mut self, tx: &SyncSender<Vec<u8>>) -> bool {
        self.0.truncate(self.0.len() & !1);
        self.0.is_empty() || tx.try_send(std::mem::take(&mut self.0)).is_ok()
    }
}

pub fn level(pcm: &[u8]) -> f64 {
    let (samples, _) = pcm.as_chunks::<2>();
    let sum = samples
        .iter()
        .map(|&b| (f64::from(i16::from_le_bytes(b)) / 32768.).powi(2))
        .sum::<f64>();
    let power = sum / samples.len().max(1) as f64;
    ((10. * power.log10() + 50.) / 50.).clamp(0., 1.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_loss_before_release_drops_the_tail() {
        let (tx, pcm) = sync_channel(1);
        tx.send(vec![1; 20]).unwrap();
        let r = Recording {
            live: false,
            stop: Some(Box::new(|| false)),
            pcm,
            last: Instant::now(),
            warned: false,
        };
        assert!(!r.finish(|_| panic!("failed recording was sent")).unwrap());
    }

    #[test]
    fn late_talk_cannot_reopen_after_release() {
        let gate = Gate::default();
        let pressed = Instant::now();
        gate.release(false);
        assert!(gate.released(false, pressed));
        assert!(!gate.released(true, pressed));
        assert!(!gate.cancelled(pressed));
        gate.cancel();
        assert!(gate.cancelled(pressed));
        assert!(gate.released(true, pressed));
    }

    #[test]
    fn forty_ms_and_sample_aligned_tail() {
        let (tx, rx) = sync_channel(3);
        let mut buf = Chunker::default();
        assert!(buf.push(&[1; 410], &tx));
        assert!(buf.push(&[1; 1517], &tx));
        buf.flush(&tx);
        drop(tx);
        assert_eq!(rx.into_iter().map(|v| v.len()).collect::<Vec<_>>(), [1920, 6]);
        assert_eq!(level(&[0; 20]), 0.);
        assert_eq!(level(&[0, 0, 255]), 0.);
        assert_eq!(level(&i16::MIN.to_le_bytes()), 1.);
        assert!((level(&3277i16.to_le_bytes()) - 0.6).abs() < 0.001);
    }

    #[test]
    fn stalls_warn_once_silent_pcm_recovers_then_stop() {
        let (tx, pcm) = sync_channel(1);
        let mut mic = Recording {
            live: true,
            stop: None,
            pcm,
            last: Instant::now(),
            warned: false,
        };
        assert_eq!(mic.health(Duration::from_millis(1999)), Health::Healthy);
        assert_eq!(mic.health(Duration::from_secs(2)), Health::Warn);
        assert_eq!(mic.health(Duration::from_secs(3)), Health::Healthy);
        tx.send(vec![0; CHUNK]).unwrap();
        assert_eq!(mic.read(|_| Ok(())).unwrap(), Health::Healthy);
        assert_eq!(mic.health(Duration::from_secs(2)), Health::Warn);
        assert_eq!(mic.health(Duration::from_secs(12)), Health::Stop);
    }
}
