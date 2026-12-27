//! PulseAudio protocol, which PipeWire speaks too.

use std::cell::RefCell;
use std::rc::Rc;

use anyhow::{anyhow, bail, Context as _, Result};
use libpulse_binding as pulse;
use libpulse_simple_binding::Simple;
use pulse::callbacks::ListResult;
use pulse::context::{Context, FlagSet, State};
use pulse::def::BufferAttr;
use pulse::mainloop::standard::{IterateResult, Mainloop};
use pulse::operation;
use pulse::proplist::properties::{APPLICATION_NAME, APPLICATION_PROCESS_ID};
use pulse::sample::{Format, Spec};
use pulse::stream::Direction;

use super::{Device, Input, InputKind, Output, Recorder, VirtualMic};

const SINK: &str = "solo_out";
const SOURCE: &str = "solo_microphone";
const LABEL: &str = "Solo Microphone";

pub fn init_thread() {}

struct Stream(Simple);

impl Stream {
    fn open(direction: Direction, device: Option<&str>, channels: u8, what: &str) -> Result<Self> {
        let spec = Spec { format: Format::FLOAT32NE, channels, rate: solo_dsp::SAMPLE_RATE };
        let block = (solo_dsp::BLOCK * channels as usize * 4) as u32;
        let attr = BufferAttr {
            maxlength: u32::MAX,
            tlength: block * 3 / 2,
            prebuf: block,
            minreq: block / 2,
            fragsize: block,
        };
        Simple::new(None, "Solo", direction, device, what, &spec, None, Some(&attr))
            .map(Self)
            .map_err(|e| anyhow!("{what}: {e}"))
    }
}

impl Input for Stream {
    fn read(&mut self, buf: &mut [f32]) -> Result<()> {
        // SAFETY: any bit pattern is a valid f32, and the slice covers exactly `buf`.
        let bytes = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), size_of_val(buf)) };
        self.0.read(bytes).map_err(|e| anyhow!("{e}"))
    }
}

impl Output for Stream {
    fn write(&mut self, buf: &[f32]) -> Result<()> {
        // SAFETY: f32 has no padding, and the slice covers exactly `buf`.
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size_of_val(buf)) };
        self.0.write(bytes).map_err(|e| anyhow!("{e}"))
    }
}

/// Connection for asking about devices and changing them.
pub struct Control {
    mainloop: Mainloop,
    context: Context,
}

impl Drop for Control {
    fn drop(&mut self) {
        self.context.disconnect();
    }
}

impl Control {
    pub fn new() -> Result<Self> {
        let mut mainloop = Mainloop::new().context("no main loop")?;
        let mut context = Context::new(&mainloop, "Solo").context("no context")?;
        context.connect(None, FlagSet::NOFLAGS, None).map_err(|e| anyhow!("no sound server: {e}"))?;
        loop {
            step(&mut mainloop)?;
            match context.get_state() {
                State::Ready => break,
                State::Failed | State::Terminated => bail!("no sound server is running"),
                _ => {}
            }
        }
        Ok(Self { mainloop, context })
    }

    fn finish<T: ?Sized>(&mut self, op: pulse::operation::Operation<T>) -> Result<()> {
        while op.get_state() == operation::State::Running {
            step(&mut self.mainloop)?;
            if self.context.get_state() != State::Ready {
                bail!("the sound server closed the connection");
            }
        }
        Ok(())
    }

    fn sources(&mut self) -> Result<Vec<Source>> {
        let found = Rc::new(RefCell::new(Vec::new()));
        let sink = found.clone();
        let op = self.context.introspect().get_source_info_list(move |r| {
            if let ListResult::Item(i) = r {
                sink.borrow_mut().push(Source {
                    index: i.index,
                    name: text(&i.name),
                    label: text(&i.description),
                    monitor: i.monitor_of_sink.is_some(),
                });
            }
        });
        self.finish(op)?;
        Ok(found.take())
    }

    /// Name and description of every output.
    fn sinks(&mut self) -> Result<Vec<Device>> {
        let found = Rc::new(RefCell::new(Vec::new()));
        let sink = found.clone();
        let op = self.context.introspect().get_sink_info_list(move |r| {
            if let ListResult::Item(i) = r {
                sink.borrow_mut().push(Device { id: text(&i.name), name: text(&i.description) });
            }
        });
        self.finish(op)?;
        Ok(found.take())
    }

    /// Default output and default input.
    fn defaults(&mut self) -> Result<(String, String)> {
        let found = Rc::new(RefCell::new(Default::default()));
        let sink = found.clone();
        let op = self.context.introspect().get_server_info(move |i| {
            *sink.borrow_mut() = (text(&i.default_sink_name), text(&i.default_source_name));
        });
        self.finish(op)?;
        Ok(found.take())
    }

    fn load(&mut self, module: &str, args: &str) -> Result<()> {
        let id = Rc::new(RefCell::new(u32::MAX));
        let sink = id.clone();
        let op = self.context.introspect().load_module(module, args, move |i| *sink.borrow_mut() = i);
        self.finish(op)?;
        if *id.borrow() == u32::MAX {
            bail!("the sound server refused to load {module}");
        }
        Ok(())
    }

    pub fn microphones(&mut self) -> Result<Vec<Device>> {
        let sources = self.sources()?;
        Ok(sources
            .into_iter()
            .filter(|s| !s.monitor && s.name != SOURCE)
            .map(|s| Device { id: s.name, name: s.label })
            .collect())
    }

    pub fn speakers(&mut self) -> Result<Vec<Device>> {
        Ok(self.sinks()?.into_iter().filter(|s| s.id != SINK).collect())
    }

    /// The mic to use: the wanted one if it is plugged in, else the default.
    pub fn pick_microphone(&mut self, wanted: Option<&str>) -> Result<Device> {
        let default = self.defaults()?.1;
        pick(self.microphones()?, wanted, &default).context("No microphone found")
    }

    pub fn pick_speaker(&mut self, wanted: Option<&str>) -> Result<Device> {
        let default = self.defaults()?.0;
        pick(self.speakers()?, wanted, &default).context("No speakers or headphones found")
    }

    /// Creates the "Solo Microphone" that call apps can choose.
    pub fn prepare_virtual_mic(&mut self) -> Result<VirtualMic> {
        let before = self.defaults()?;
        if !self.sinks()?.iter().any(|s| s.id == SINK) {
            self.load(
                "module-null-sink",
                &format!(
                    "sink_name={SINK} rate=48000 channels=1 channel_map=mono \
                     sink_properties='device.description=\"Solo (internal)\"'"
                ),
            )?;
        }
        if !self.sources()?.iter().any(|s| s.name == SOURCE) {
            self.load(
                "module-remap-source",
                &format!(
                    "master={SINK}.monitor source_name={SOURCE} channels=1 channel_map=mono master_channel_map=mono \
                     source_properties='device.description=\"{LABEL}\"'"
                ),
            )?;
        }
        // Some setups switch to every new output. The user's sound must stay where it was.
        let after = self.defaults()?;
        if after.0 == SINK && before.0 != SINK && !before.0.is_empty() {
            let op = self.context.set_default_sink(&before.0, |_| {});
            self.finish(op)?;
        }
        Ok(VirtualMic::Ready(LABEL.into()))
    }

    pub fn remove_virtual_mic(&mut self) -> Result<()> {
        let found = Rc::new(RefCell::new(Vec::new()));
        let sink = found.clone();
        let op = self.context.introspect().get_module_info_list(move |r| {
            if let ListResult::Item(i) = r {
                let args = text(&i.argument);
                if args.contains(&format!("sink_name={SINK} ")) || args.contains(&format!("source_name={SOURCE} ")) {
                    sink.borrow_mut().push(i.index);
                }
            }
        });
        self.finish(op)?;
        for id in found.take() {
            let op = self.context.introspect().unload_module(id, |_| {});
            self.finish(op)?;
        }
        Ok(())
    }

    /// The default output is Solo's own device, so other apps play into the call.
    pub fn sound_goes_to_solo(&mut self) -> Result<bool> {
        Ok(self.defaults()?.0 == SINK)
    }

    pub fn recorders(&mut self) -> Result<Vec<Recorder>> {
        let sources = self.sources()?;
        let own = std::process::id().to_string();
        let found = Rc::new(RefCell::new(Vec::new()));
        let sink = found.clone();
        let op = self.context.introspect().get_source_output_info_list(move |r| {
            if let ListResult::Item(i) = r {
                // Streams without a client belong to the sound server itself, and
                // volume meters record only peaks.
                let meter = i.resample_method.as_deref() == Some("peaks");
                if i.client.is_none() || meter || i.proplist.get_str(APPLICATION_PROCESS_ID).as_deref() == Some(&own) {
                    return;
                }
                let app = i.proplist.get_str(APPLICATION_NAME).unwrap_or_else(|| text(&i.name));
                sink.borrow_mut().push((i.index, app, i.source));
            }
        });
        self.finish(op)?;
        let list = found.take();
        Ok(list
            .into_iter()
            .filter_map(|(id, app, source)| {
                let source = sources.iter().find(|s| s.index == source)?;
                let kind = if source.name == SOURCE {
                    InputKind::Solo
                } else if source.monitor {
                    InputKind::Desktop
                } else {
                    InputKind::Microphone
                };
                Some(Recorder { id, app, input: source.label.clone(), kind })
            })
            .collect())
    }

    /// Switches a recording app over to the Solo Microphone.
    pub fn use_solo(&mut self, recorder: u32) -> Result<()> {
        let done = Rc::new(RefCell::new(false));
        let sink = done.clone();
        let mut ask = self.context.introspect();
        let op = ask.move_source_output_by_name(recorder, SOURCE, Some(Box::new(move |ok| *sink.borrow_mut() = ok)));
        self.finish(op)?;
        if !*done.borrow() {
            bail!("The sound server refused the switch");
        }
        Ok(())
    }

    pub fn open_microphone(&mut self, device: &Device) -> Result<Box<dyn Input>> {
        Ok(Box::new(Stream::open(Direction::Record, Some(&device.id), 1, "Microphone")?))
    }

    /// Everything the given output plays, in stereo.
    pub fn open_playback_tap(&mut self, device: &Device) -> Result<Box<dyn Input>> {
        Ok(Box::new(Stream::open(Direction::Record, Some(&format!("{}.monitor", device.id)), 2, "Desktop sound")?))
    }

    pub fn open_virtual_mic(&mut self) -> Result<Box<dyn Output>> {
        Ok(Box::new(Stream::open(Direction::Playback, Some(SINK), 1, "Clean voice")?))
    }

    pub fn open_speaker(&mut self, device: &Device) -> Result<Box<dyn Output>> {
        Ok(Box::new(Stream::open(Direction::Playback, Some(&device.id), 1, "Preview")?))
    }
}

struct Source {
    index: u32,
    name: String,
    label: String,
    monitor: bool,
}

fn text(s: &Option<std::borrow::Cow<'_, str>>) -> String {
    s.as_deref().unwrap_or_default().to_owned()
}

fn pick(devices: Vec<Device>, wanted: Option<&str>, default: &str) -> Option<Device> {
    let by = |id: &str| devices.iter().find(|d| d.id == id).cloned();
    wanted.and_then(by).or_else(|| by(default)).or_else(|| devices.first().cloned())
}

fn step(mainloop: &mut Mainloop) -> Result<()> {
    match mainloop.iterate(true) {
        IterateResult::Success(_) => Ok(()),
        _ => bail!("the sound server connection broke"),
    }
}
