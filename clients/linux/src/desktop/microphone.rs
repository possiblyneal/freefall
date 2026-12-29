//! Native input adapted from walidboulanouar/freefall #1916 (audio_pw)
//! and #1958 (format validation). Only the loop thread touches PipeWire.
use super::audio::{Chunker, Gate, UNAVAILABLE};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use spa::param::audio::{AudioFormat, AudioInfoRaw};
use spa::param::format::{MediaSubtype, MediaType};
use spa::pod::Pod;
use std::{cell::RefCell, rc::Rc, sync::mpsc::SyncSender};

pub fn start(
    device: Option<&str>,
    tx: SyncSender<Vec<u8>>,
    stop: pw::channel::Sender<()>,
    rx: pw::channel::Receiver<()>,
    gate: Gate,
) -> Result<Box<dyn FnOnce() -> bool>, &'static str> {
    let target = device.filter(|s| !s.is_empty()).map(String::from);
    if target
        .as_ref()
        .is_some_and(|d| d.ends_with(".monitor") || d.contains('\0'))
    {
        return Err(UNAVAILABLE);
    }
    let worker = std::thread::Builder::new()
        .name("freefall-mic".into())
        .spawn(move || capture(target, tx, rx))
        .map_err(|_| UNAVAILABLE)?;
    Ok(Box::new(move || {
        let _ = stop.send(());
        finish(worker, std::time::Duration::from_secs(1), &gate)
    }))
}

fn format() -> Result<Vec<u8>, ()> {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::S16LE);
    info.set_rate(24_000);
    info.set_channels(1);
    let object = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(object))
        .map(|v| v.0.into_inner())
        .map_err(|_| ())
}

fn valid(pod: &Pod) -> bool {
    let mut info = AudioInfoRaw::default();
    matches!(
        spa::param::format_utils::parse_format(pod),
        Ok((MediaType::Audio, MediaSubtype::Raw))
    ) && info.parse(pod).is_ok()
        && info.format() == AudioFormat::S16LE
        && info.rate() == 24_000
        && info.channels() == 1
}

fn capture(target: Option<String>, tx: SyncSender<Vec<u8>>, stop: pw::channel::Receiver<()>) -> Result<(), ()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|_| ())?;
    let quit = mainloop.clone();
    let ended = Rc::new(std::cell::Cell::new(false));
    let requested = ended.clone();
    let _stop = stop.attach(mainloop.loop_(), move |_| {
        requested.set(true);
        quit.quit();
    });
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|_| ())?;
    let core = context.connect_rc(None).map_err(|_| ())?;
    let mut props = properties! {
        *pw::keys::MEDIA_TYPE=>"Audio",
        *pw::keys::MEDIA_CATEGORY=>"Capture",
        *pw::keys::MEDIA_ROLE=>"Communication",
        *pw::keys::NODE_LATENCY=>"480/24000",
        "application.name"=>"Freefall",
        "application.id"=>"ai.freefall.app",
    };
    if let Some(device) = target {
        // A missing selected input must not silently open the default.
        props.insert("target.object", device.as_str());
        props.insert("node.dont-fallback", "true");
        props.insert("node.dont-reconnect", "true");
    }
    let stream = pw::stream::StreamBox::new(&core, "Freefall microphone", props).map_err(|_| ())?;
    let quit = mainloop.clone();
    let failed = mainloop.clone();
    let pending = Rc::new(RefCell::new(Chunker::default()));
    let chunks = pending.clone();
    let output = tx.clone();
    let _listener = stream
        .add_local_listener_with_user_data(false)
        .state_changed(move |_, _, _, state| {
            if matches!(
                state,
                pw::stream::StreamState::Error(_) | pw::stream::StreamState::Unconnected
            ) {
                quit.quit();
            }
        })
        .param_changed(|_, accepted, id, param| {
            if id == spa::param::ParamType::Format.as_raw() {
                *accepted = param.is_some_and(valid);
            }
        })
        .process(move |stream, accepted| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            if !*accepted {
                return;
            }
            let Some(data) = buffer.datas_mut().first_mut() else {
                return;
            };
            let offset = data.chunk().offset() as usize;
            let size = data.chunk().size() as usize;
            let Some(bytes) = data.data().and_then(|b| b.get(offset..offset.saturating_add(size))) else {
                return;
            };
            if !size.is_multiple_of(2) || !chunks.borrow_mut().push(bytes, &output) {
                failed.quit();
            }
        })
        .register()
        .map_err(|_| ())?;
    let params = format()?;
    stream
        .connect(
            spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut [Pod::from_bytes(&params).ok_or(())?],
        )
        .map_err(|_| ())?;
    mainloop.run();
    if !ended.get() || !pending.borrow_mut().flush(&tx) {
        return Err(());
    }
    Ok(())
}

// Never wait indefinitely for a PipeWire loop that stopped servicing
// events. A timeout poisons this worker so the process releases the stream.
fn finish(worker: std::thread::JoinHandle<Result<(), ()>>, timeout: std::time::Duration, gate: &Gate) -> bool {
    let start = std::time::Instant::now();
    while !worker.is_finished() {
        if start.elapsed() >= timeout {
            gate.stall();
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    matches!(worker.join(), Ok(Ok(())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn stalled_microphone_teardown_is_bounded() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let _ = rx.recv_timeout(Duration::from_millis(500));
            Ok(())
        });
        let gate = Gate::default();
        assert!(!finish(worker, Duration::from_millis(30), &gate));
        assert!(gate.check().is_err());
        drop(tx);
        let gate = Gate::default();
        assert!(finish(std::thread::spawn(|| Ok(())), Duration::from_secs(2), &gate));
        assert!(gate.check().is_ok());
    }
}
