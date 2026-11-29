mod editor;

use editor::StudioAudioCasterEditor;
use nice_plug::editor::dpi::LogicalSize;
use nice_plug::prelude::*;
use nice_plug_egui::{
    EguiEditor, EguiEditorState, EguiNiceSettings, RepaintNotifier, create_egui_editor,
};
use parking_lot::Mutex;
use std::net::Ipv4Addr;
use std::num::NonZeroU32;
use std::sync::Arc;
use studio_audio_core::{
    AudioFrame, AudioProducer, AudioRuntime, AudioRuntimeConfig, RuntimeControl, RuntimeStatus,
    TransportStats, VBAN_DEFAULT_PORT, VbanPacketConfig, audio_transport,
};

const INITIAL_SIZE: LogicalSize<f32> = LogicalSize::new(1120.0, 820.0);
const MINIMUM_SIZE: LogicalSize<f32> = LogicalSize::new(900.0, 700.0);

#[derive(Enum, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum JitterBuffer {
    #[name = "30 ms"]
    Low,
    #[default]
    #[name = "60 ms"]
    Normal,
    #[name = "120 ms"]
    High,
}

impl JitterBuffer {
    pub fn milliseconds(self) -> u32 {
        match self {
            Self::Low => 30,
            Self::Normal => 60,
            Self::High => 120,
        }
    }
}

#[derive(Params)]
pub struct StudioAudioCasterParams {
    #[id = "web_enabled"]
    pub web_enabled: BoolParam,
    #[id = "http_port"]
    pub http_port: IntParam,
    #[id = "jitter"]
    pub jitter: EnumParam<JitterBuffer>,
    #[id = "vban_enabled"]
    pub vban_enabled: BoolParam,
    #[id = "vban_port"]
    pub vban_port: IntParam,
    #[persist = "vban_destination"]
    pub vban_destination: Mutex<String>,
    #[persist = "vban_stream_name"]
    pub vban_stream_name: Mutex<String>,
    #[persist = "stream_title"]
    pub stream_title: Mutex<String>,
    #[persist = "manual_project"]
    pub manual_project: Mutex<String>,
    #[persist = "http_port_saved"]
    pub http_port_saved: Mutex<String>,
    #[persist = "jitter_saved"]
    pub jitter_saved: Mutex<String>,
}

impl Default for StudioAudioCasterParams {
    fn default() -> Self {
        Self {
            web_enabled: BoolParam::new("Web Server", true),
            http_port: IntParam::new(
                "HTTP Port",
                8890,
                IntRange::Linear {
                    min: 1024,
                    max: 65_535,
                },
            ),
            jitter: EnumParam::new("Jitter Buffer", JitterBuffer::Normal),
            vban_enabled: BoolParam::new("VBAN TX", false),
            vban_port: IntParam::new(
                "VBAN Port",
                i32::from(VBAN_DEFAULT_PORT),
                IntRange::Linear {
                    min: 1,
                    max: 65_535,
                },
            ),
            vban_destination: Mutex::new("192.168.1.100".into()),
            vban_stream_name: Mutex::new("StudioCaster".into()),
            stream_title: Mutex::new("Studio Audio Caster".into()),
            manual_project: Mutex::new(String::new()),
            http_port_saved: Mutex::new(String::new()),
            jitter_saved: Mutex::new(String::new()),
        }
    }
}

pub struct StudioAudioCaster {
    params: Arc<StudioAudioCasterParams>,
    producer: Option<AudioProducer>,
    runtime: Option<AudioRuntime>,
    stats: Arc<TransportStats>,
    status: Arc<RuntimeStatus>,
    editor_state: Arc<EguiEditorState>,
    repaint_notifier: RepaintNotifier,
    initial_editor: Option<StudioAudioCasterEditor>,
    runtime_control: Arc<Mutex<Option<RuntimeControl>>>,
}

impl Default for StudioAudioCaster {
    fn default() -> Self {
        let stats = TransportStats::shared();
        let status = RuntimeStatus::new(stats.clone());
        let params = Arc::new(StudioAudioCasterParams::default());
        let runtime_control = Arc::new(Mutex::new(None));
        let initial_editor =
            StudioAudioCasterEditor::new(params.clone(), status.clone(), runtime_control.clone());

        Self {
            params,
            producer: None,
            runtime: None,
            stats,
            status,
            editor_state: EguiEditorState::from_size(INITIAL_SIZE, 1.0),
            repaint_notifier: RepaintNotifier::new(),
            initial_editor: Some(initial_editor),
            runtime_control,
        }
    }
}

impl StudioAudioCaster {
    fn stop_runtime(&mut self) {
        self.runtime.take();
        *self.runtime_control.lock() = None;
        self.producer = None;
    }

    fn persisted_http_port(&self) -> u16 {
        self.params
            .http_port_saved
            .lock()
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .unwrap_or_else(|| self.params.http_port.value().clamp(1, 65_535) as u16)
    }

    fn persisted_jitter(&self) -> JitterBuffer {
        match self.params.jitter_saved.lock().as_str() {
            "30" => JitterBuffer::Low,
            "60" => JitterBuffer::Normal,
            "120" => JitterBuffer::High,
            _ => self.params.jitter.value(),
        }
    }

    fn vban_config(&self) -> Option<VbanPacketConfig> {
        if !self.params.vban_enabled.value() {
            return None;
        }

        let destination_text = self.params.vban_destination.lock().clone();
        let destination = match destination_text.parse::<Ipv4Addr>() {
            Ok(destination) => destination,
            Err(error) => {
                self.status
                    .set_error(format!("Invalid VBAN destination IPv4 address: {error}"));
                return None;
            }
        };
        let stream_name = self.params.vban_stream_name.lock().clone();
        Some(VbanPacketConfig {
            destination,
            port: self.params.vban_port.value().clamp(1, 65_535) as u16,
            stream_name,
        })
    }
}

impl Plugin for StudioAudioCaster {
    const NAME: &'static str = "Studio Audio Caster";
    const VENDOR: &'static str = "DJansen";
    const URL: &'static str = "https://github.com/djansen1987/StudioAudioCaster";
    const EMAIL: &'static str = "noreply@example.com";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: NonZeroU32::new(2),
        main_output_channels: NonZeroU32::new(2),
        aux_input_ports: &[],
        aux_output_ports: &[],
        names: PortNames::const_default(),
    }];

    const MIDI_INPUT: MidiConfig = MidiConfig::None;
    const SAMPLE_ACCURATE_AUTOMATION: bool = false;

    type Editor = EguiEditor<StudioAudioCasterEditor>;
    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Self::Editor> {
        self.editor_state = EguiEditorState::from_size(INITIAL_SIZE, 1.0);
        create_egui_editor(
            self.editor_state.clone(),
            self.repaint_notifier.clone(),
            EguiNiceSettings::new()
                .with_tile("Studio Audio Caster")
                .with_repaint_poll_interval(std::time::Duration::from_millis(100))
                .with_resize_hint(ResizeHint::resizable().with_min_logical_size(MINIMUM_SIZE)),
            self.initial_editor.take()?,
        )
    }

    fn activate(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        _context: &mut impl ActivateContext<Self>,
    ) -> bool {
        self.stop_runtime();
        self.status.clear_error();
        self.status
            .set_stream_title(self.params.stream_title.lock().clone());
        self.status
            .set_manual_project(self.params.manual_project.lock().clone());

        let capacity = (buffer_config.sample_rate as usize / 2).max(8192);
        let (producer, consumer) = audio_transport(capacity, self.stats.clone());
        let config = AudioRuntimeConfig {
            sample_rate: buffer_config.sample_rate as u32,
            http_port: self.persisted_http_port(),
            jitter_ms: self.persisted_jitter().milliseconds(),
            web_enabled: self.params.web_enabled.value(),
            vban: self.vban_config(),
        };
        let runtime = match AudioRuntime::start(consumer, config, self.status.clone()) {
            Ok(runtime) => runtime,
            Err(error) => {
                self.status
                    .set_error(format!("Audio runtime failed to start: {error}"));
                return false;
            }
        };

        self.producer = Some(producer);
        *self.runtime_control.lock() = Some(runtime.control());
        self.runtime = Some(runtime);
        self.repaint_notifier.request_repaint();
        true
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        _context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        if let Some(producer) = self.producer.as_mut() {
            for channels in buffer.iter_samples() {
                let mut frame = AudioFrame::default();
                for (sample, channel) in frame.channels.iter_mut().zip(channels) {
                    *sample = *channel;
                }
                let _ = producer.push(frame);
            }
        }

        ProcessStatus::Normal
    }

    fn deactivate(&mut self) {
        self.stop_runtime();
    }
}

impl Vst3Plugin for StudioAudioCaster {
    const VST3_CLASS_ID: [u8; 16] = *b"StuAudioCaster01";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Fx, Vst3SubCategory::Tools];
}

nice_export_vst3!(StudioAudioCaster);
