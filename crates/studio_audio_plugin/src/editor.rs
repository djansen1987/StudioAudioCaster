use crate::{JitterBuffer, StudioAudioCasterParams};
use egui::{Color32, FontId, RichText, Stroke, TextureHandle, Vec2};
use nice_plug::context::gui::GuiContext;
use nice_plug::prelude::TrackInfo;
use nice_plug_egui::{Frame, NiceEguiApp};
use parking_lot::Mutex;
use qrcode::Color;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::sync::mpsc;
use studio_audio_core::{RuntimeControl, RuntimeStatus, RuntimeStatusSnapshot, VbanPacketConfig};

struct QrRaster {
    payload: String,
    width: usize,
    pixels: Vec<u8>,
}

pub struct StudioAudioCasterEditor {
    params: Arc<StudioAudioCasterParams>,
    status: Arc<RuntimeStatus>,
    runtime_control: Arc<Mutex<Option<RuntimeControl>>>,
    gui_context: Option<GuiContext>,

    lan_ip: Option<Ipv4Addr>,
    lan_receiver: Option<mpsc::Receiver<Option<Ipv4Addr>>>,
    qr_receiver: Option<mpsc::Receiver<Result<QrRaster, String>>>,
    qr_payload: String,
    qr_texture: Option<TextureHandle>,
    qr_error: Option<String>,

    web_enabled_input: bool,
    http_port_input: String,
    http_port_applied: u16,
    jitter_input: JitterBuffer,
    vban_enabled_input: bool,
    vban_port_input: String,
    vban_destination_input: String,
    vban_stream_name_input: String,
    stream_title_input: String,
    manual_project_input: String,
}

impl StudioAudioCasterEditor {
    pub fn new(
        params: Arc<StudioAudioCasterParams>,
        status: Arc<RuntimeStatus>,
        runtime_control: Arc<Mutex<Option<RuntimeControl>>>,
    ) -> Self {
        let vban_destination_input = params.vban_destination.lock().clone();
        let vban_stream_name_input = params.vban_stream_name.lock().clone();
        let stream_title_input = params.stream_title.lock().clone();
        let manual_project_input = params.manual_project.lock().clone();
        let jitter_input = match params.jitter_saved.lock().as_str() {
            "30" => JitterBuffer::Low,
            "60" => JitterBuffer::Normal,
            "120" => JitterBuffer::High,
            _ => params.jitter.value(),
        };
        Self {
            web_enabled_input: params.web_enabled.value(),
            http_port_input: persisted_or_parameter_port(&params),
            http_port_applied: persisted_or_parameter_port(&params).parse().unwrap_or(8890),
            jitter_input,
            vban_enabled_input: params.vban_enabled.value(),
            vban_port_input: params.vban_port.value().to_string(),
            vban_destination_input,
            vban_stream_name_input,
            stream_title_input,
            manual_project_input,
            params,
            status,
            runtime_control,
            gui_context: None,
            lan_ip: None,
            lan_receiver: None,
            qr_receiver: None,
            qr_payload: String::new(),
            qr_texture: None,
            qr_error: None,
        }
    }

    fn reload_inputs(&mut self) {
        self.web_enabled_input = self.params.web_enabled.value();
        self.http_port_input = persisted_or_parameter_port(&self.params);
        self.http_port_applied = self
            .http_port_input
            .parse()
            .unwrap_or_else(|_| self.params.http_port.value().clamp(1, 65_535) as u16);
        self.jitter_input = match self.params.jitter_saved.lock().as_str() {
            "30" => JitterBuffer::Low,
            "60" => JitterBuffer::Normal,
            "120" => JitterBuffer::High,
            _ => self.params.jitter.value(),
        };
        self.vban_enabled_input = self.params.vban_enabled.value();
        self.vban_port_input = self.params.vban_port.value().to_string();
        self.vban_destination_input = self.params.vban_destination.lock().clone();
        self.vban_stream_name_input = self.params.vban_stream_name.lock().clone();
        self.stream_title_input = self.params.stream_title.lock().clone();
        self.manual_project_input = self.params.manual_project.lock().clone();
        self.status
            .set_manual_project(self.manual_project_input.clone());
        self.status
            .set_stream_title(self.stream_title_input.clone());
    }

    fn refresh_lan_ip(&mut self) {
        if self.lan_receiver.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.lan_receiver = Some(receiver);
        if let Err(error) = std::thread::Builder::new()
            .name("studio-lan-discovery".into())
            .spawn(move || {
                let _ = sender.send(find_lan_ipv4());
            })
        {
            self.lan_receiver = None;
            self.status
                .set_error(format!("Failed to start LAN detection: {error}"));
        }
    }

    fn poll_background_work(&mut self, context: &egui::Context) {
        if let Some(receiver) = self.lan_receiver.as_ref()
            && let Ok(lan_ip) = receiver.try_recv()
        {
            self.lan_ip = lan_ip;
            self.lan_receiver = None;
            self.qr_payload.clear();
            self.qr_texture = None;
        }

        if let Some(receiver) = self.qr_receiver.as_ref()
            && let Ok(result) = receiver.try_recv()
        {
            match result {
                Ok(raster) if raster.payload == self.qr_payload => {
                    let texture_image =
                        egui::ColorImage::from_rgba_unmultiplied([raster.width; 2], &raster.pixels);
                    self.qr_texture = Some(context.load_texture(
                        "studio-audio-caster-qr",
                        texture_image,
                        egui::TextureOptions::NEAREST,
                    ));
                    self.qr_error = None;
                }
                Ok(_) => {}
                Err(error) => self.qr_error = Some(error),
            }
            self.qr_receiver = None;
        }
    }

    fn ensure_qr(&mut self, payload: &str) {
        if payload == self.qr_payload || self.qr_receiver.is_some() {
            return;
        }

        self.qr_payload = payload.to_owned();
        self.qr_texture = None;
        let payload = self.qr_payload.clone();
        let (sender, receiver) = mpsc::channel();
        self.qr_receiver = Some(receiver);
        if let Err(error) = std::thread::Builder::new()
            .name("studio-qr-renderer".into())
            .spawn(move || {
                let _ = sender.send(render_qr(&payload));
            })
        {
            self.qr_receiver = None;
            self.qr_error = Some(format!("Failed to start QR renderer: {error}"));
        }
    }

    fn apply_vban_runtime(&self) {
        let Some(control) = self.runtime_control.lock().clone() else {
            self.status
                .set_error("Start host audio processing before enabling VBAN");
            return;
        };

        if !self.vban_enabled_input {
            match control.set_vban(None) {
                Ok(()) => self.status.clear_error(),
                Err(error) => self.status.set_error(error),
            }
            return;
        }

        let destination = match self.vban_destination_input.parse::<Ipv4Addr>() {
            Ok(destination) => destination,
            Err(error) => {
                self.status
                    .set_error(format!("Invalid VBAN destination IPv4 address: {error}"));
                return;
            }
        };
        let port = match parse_port(&self.vban_port_input) {
            Ok(port) => port,
            Err(error) => {
                self.status.set_error(error);
                return;
            }
        };
        let config = VbanPacketConfig {
            destination,
            port,
            stream_name: self.vban_stream_name_input.clone(),
        };
        match control.set_vban(Some(config)) {
            Ok(()) => self.status.clear_error(),
            Err(error) => self.status.set_error(error),
        }
    }
}

impl NiceEguiApp for StudioAudioCasterEditor {
    fn build(
        &mut self,
        egui_context: egui::Context,
        gui_context: GuiContext,
        _frame: &mut Frame,
    ) -> Result<(), nice_plug_egui::baseview::HandlerError> {
        self.gui_context = Some(gui_context);
        egui_context.request_repaint_after(std::time::Duration::from_millis(100));
        self.reload_inputs();
        self.refresh_lan_ip();
        Ok(())
    }

    fn editor_closed(&mut self) {
        self.gui_context = None;
    }

    fn track_info_changed(&mut self, info: TrackInfo) {
        self.status.set_track_name(info.name().to_owned());
    }

    fn resized(&mut self, _new_size: nice_plug_egui::baseview::WindowSize) {}

    fn zoom_factor_changed(&mut self, _zoom_factor: f32) {}

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut Frame) {
        let status = self.status.snapshot();
        self.poll_background_work(ui.ctx());
        let port = self.http_port_applied;
        let web_url = self
            .lan_ip
            .map(|ip| format!("http://{ip}:{port}"))
            .unwrap_or_else(|| format!("http://localhost:{port}"));
        let flac_url = format!("{web_url}/stream.flac");
        self.ensure_qr(&web_url);

        let Some(gui_context) = self.gui_context.clone() else {
            return;
        };
        let setter = gui_context.param_setter();

        configure_visuals(ui);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
        let state = if status.starting {
            ("Starting", AMBER)
        } else if status.running {
            ("Live", ACCENT)
        } else if status.last_error.is_some() {
            ("Error", RED)
        } else {
            ("Inactive", MUTED)
        };
        let log_path = self.status.log_path();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::new()
                    .fill(BACKGROUND)
                    .inner_margin(egui::Margin::symmetric(22, 18))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("STUDIO AUDIO CASTER")
                                        .font(FontId::proportional(23.0))
                                        .strong()
                                        .color(TEXT),
                                );
                                ui.label(
                                    RichText::new(
                                        "Low-latency stereo transmission over your local network",
                                    )
                                    .color(MUTED),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    status_pill(ui, state.0, state.1);
                                },
                            );
                        });

                        ui.add_space(14.0);
                        summary_strip(ui, &status);
                        ui.add_space(12.0);

                        let available_width = ui.available_width();
                        let connection_width = 252.0;
                        let main_width = available_width - connection_width - 12.0;
                        ui.horizontal_top(|ui| {
                            ui.allocate_ui_with_layout(
                                Vec2::new(main_width, 0.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    card_frame().show(ui, |ui| {
                                        if section_heading_with_toggle(
                                            ui,
                                            "Web player",
                                            "Browser and lossless streams",
                                            self.web_enabled_input,
                                        ) {
                                            self.web_enabled_input = !self.web_enabled_input;
                                            setter.begin_set_parameter(&self.params.web_enabled);
                                            setter.set_parameter(
                                                &self.params.web_enabled,
                                                self.web_enabled_input,
                                            );
                                            setter.end_set_parameter(&self.params.web_enabled);
                                        }
                                        ui.add_space(8.0);

                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("STREAM TITLE").color(MUTED).small(),
                                            );
                                            ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut self.stream_title_input,
                                                )
                                                .desired_width(170.0),
                                            );
                                            if accent_button(ui, "Apply").clicked() {
                                                *self.params.stream_title.lock() =
                                                    self.stream_title_input.clone();
                                                self.status.set_stream_title(
                                                    self.stream_title_input.clone(),
                                                );
                                            }
                                        });
                                        ui.add_space(6.0);

                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("PROJECT NAME")
                                                    .color(MUTED)
                                                    .small(),
                                            );
                                            ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut self.manual_project_input,
                                                )
                                                .desired_width(170.0)
                                                .hint_text("Auto-detect"),
                                            );
                                            if accent_button(ui, "Apply").clicked() {
                                                *self.params.manual_project.lock() =
                                                    self.manual_project_input.clone();
                                                self.status
                                                    .set_manual_project(
                                                        self.manual_project_input.clone(),
                                                    );
                                            }
                                        });
                                        ui.add_space(6.0);

                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("HTTP PORT").color(MUTED).small(),
                                            );
                                            ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut self.http_port_input,
                                                )
                                                .desired_width(68.0)
                                                .font(FontId::monospace(13.0)),
                                            );
                                            if accent_button(ui, "Apply").clicked() {
                                                match parse_port(&self.http_port_input) {
                                                    Ok(port) => {
                                                        *self.params.http_port_saved.lock() =
                                                            port.to_string();
                                                        setter.begin_set_parameter(
                                                            &self.params.http_port,
                                                        );
                                                        setter.set_parameter(
                                                            &self.params.http_port,
                                                            i32::from(port),
                                                        );
                                                        setter.end_set_parameter(
                                                            &self.params.http_port,
                                                        );
                                                        if let Some(control) =
                                                            self.runtime_control.lock().clone()
                                                        {
                                                            match control.set_http_port(port) {
                                                                Ok(()) => {
                                                                    self.http_port_applied = port;
                                                                    self.qr_payload.clear();
                                                                }
                                                                Err(error) => {
                                                                    self.status.set_error(error)
                                                                }
                                                            }
                                                        } else {
                                                            self.status.set_error(
                                                                "Start host audio processing before changing the HTTP port",
                                                            );
                                                        }
                                                    }
                                                    Err(error) => self.status.set_error(error),
                                                }
                                            }
                                            ui.label(
                                                RichText::new("Applies immediately")
                                                    .color(MUTED)
                                                    .small(),
                                            );
                                        });

                                        ui.add_space(4.0);
                                        url_row(ui, "Player", &web_url);
                                        url_row(ui, "FLAC", &flac_url);
                                        url_row(ui, "WAV", &format!("{web_url}/stream.wav"));

                                        ui.add_space(10.0);
                                        ui.label(
                                            RichText::new("WEB PLAYER BUFFER").color(MUTED).small(),
                                        );
                                        ui.horizontal(|ui| {
                                            for value in [
                                                JitterBuffer::Low,
                                                JitterBuffer::Normal,
                                                JitterBuffer::High,
                                            ] {
                                                let selected = self.jitter_input == value;
                                                if ui
                                                    .add_sized(
                                                        [82.0, 28.0],
                                                        egui::Button::new(format!(
                                                            "{} ms",
                                                            value.milliseconds()
                                                        ))
                                                        .fill(if selected {
                                                            ACCENT_DARK
                                                        } else {
                                                            PANEL_ALT
                                                        })
                                                        .stroke(Stroke::new(
                                                            1.0,
                                                            if selected { ACCENT } else { BORDER },
                                                        ))
                                                        .corner_radius(8),
                                                    )
                                                    .clicked()
                                                {
                                                    self.jitter_input = value;
                                                    *self.params.jitter_saved.lock() =
                                                        value.milliseconds().to_string();
                                                    setter.begin_set_parameter(&self.params.jitter);
                                                    setter
                                                        .set_parameter(&self.params.jitter, value);
                                                    setter.end_set_parameter(&self.params.jitter);
                                                    if let Some(control) =
                                                        self.runtime_control.lock().clone()
                                                    {
                                                        control.set_jitter_ms(value.milliseconds());
                                                    }
                                                }
                                            }
                                        });
                                        ui.small("Used by new browser-player connections.");
                                    });

                                    ui.add_space(12.0);
                                    card_frame().show(ui, |ui| {
                                        if section_heading_with_toggle(
                                            ui,
                                            "VBAN",
                                            "UDP stereo transmitter",
                                            self.vban_enabled_input,
                                        ) {
                                            self.vban_enabled_input = !self.vban_enabled_input;
                                            setter.begin_set_parameter(&self.params.vban_enabled);
                                            setter.set_parameter(
                                                &self.params.vban_enabled,
                                                self.vban_enabled_input,
                                            );
                                            setter.end_set_parameter(&self.params.vban_enabled);
                                            self.apply_vban_runtime();
                                        }
                                        ui.add_space(8.0);
                                        egui::Grid::new("vban-settings")
                                            .num_columns(2)
                                            .spacing([12.0, 7.0])
                                            .show(ui, |ui| {
                                                field_label(ui, "Destination IPv4");
                                                ui.add(
                                                    egui::TextEdit::singleline(
                                                        &mut self.vban_destination_input,
                                                    )
                                                    .desired_width(main_width - 170.0)
                                                    .font(FontId::monospace(13.0)),
                                                );
                                                ui.end_row();
                                                field_label(ui, "Destination port");
                                                ui.add(
                                                    egui::TextEdit::singleline(
                                                        &mut self.vban_port_input,
                                                    )
                                                    .desired_width(90.0)
                                                    .font(FontId::monospace(13.0)),
                                                );
                                                ui.end_row();
                                                field_label(ui, "Stream name");
                                                ui.add(
                                                    egui::TextEdit::singleline(
                                                        &mut self.vban_stream_name_input,
                                                    )
                                                    .desired_width(main_width - 170.0),
                                                );
                                                ui.end_row();
                                            });
                                        ui.add_space(6.0);
                                        if accent_button(ui, "Apply VBAN settings").clicked() {
                                            match parse_port(&self.vban_port_input) {
                                                Ok(port) => {
                                                    setter.begin_set_parameter(
                                                        &self.params.vban_port,
                                                    );
                                                    setter.set_parameter(
                                                        &self.params.vban_port,
                                                        i32::from(port),
                                                    );
                                                    setter
                                                        .end_set_parameter(&self.params.vban_port);
                                                    *self.params.vban_destination.lock() =
                                                        self.vban_destination_input.clone();
                                                    *self.params.vban_stream_name.lock() =
                                                        self.vban_stream_name_input.clone();
                                                    self.apply_vban_runtime();
                                                }
                                                Err(error) => self.status.set_error(error),
                                            }
                                        }
                                    });
                                },
                            );

                            ui.add_space(12.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(connection_width, 0.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    card_frame().show(ui, |ui| {
                                        section_heading(
                                            ui,
                                            "Connection",
                                            "Scan with a mobile device",
                                        );
                                        ui.add_space(8.0);
                                        ui.vertical_centered(|ui| {
                                            if let Some(texture) = &self.qr_texture {
                                                egui::Frame::new()
                                                    .fill(Color32::WHITE)
                                                    .corner_radius(8.0)
                                                    .inner_margin(8.0)
                                                    .show(ui, |ui| {
                                                        ui.add(
                                                            egui::Image::new(texture)
                                                                .fit_to_exact_size(Vec2::splat(
                                                                    176.0,
                                                                )),
                                                        );
                                                    });
                                            } else if self.qr_receiver.is_some() {
                                                ui.spinner();
                                                ui.label("Generating QR code...");
                                            } else if let Some(error) = &self.qr_error {
                                                ui.colored_label(RED, error);
                                            }
                                        });
                                        ui.add_space(12.0);
                                        field_label(ui, "LAN ADDRESS");
                                        ui.label(
                                            RichText::new(
                                                self.lan_ip
                                                    .map(|ip| ip.to_string())
                                                    .unwrap_or_else(|| "Unavailable".into()),
                                            )
                                            .font(FontId::monospace(14.0))
                                            .strong()
                                            .color(TEXT),
                                        );
                                        if self.lan_receiver.is_some() {
                                            ui.small("Detecting network interface...");
                                        } else if self.lan_ip.is_none() {
                                            ui.colored_label(
                                                AMBER,
                                                "No private LAN address was detected.",
                                            );
                                        }
                                        ui.add_space(12.0);
                                        ui.separator();
                                        ui.add_space(8.0);
                                        metric_row(
                                            ui,
                                            "Buffer",
                                            &format!("{} ms", self.jitter_input.milliseconds()),
                                        );
                                        metric_row(
                                            ui,
                                            "Web clients",
                                            &status.websocket_clients.to_string(),
                                        );
                                        metric_row(
                                            ui,
                                            "VBAN packets",
                                            &status.packets_sent.to_string(),
                                        );
                                        metric_row(
                                            ui,
                                            "Input drops",
                                            &status.frames_dropped.to_string(),
                                        );
                                        metric_row(
                                            ui,
                                            "Client drops",
                                            &status.dropped_client_blocks.to_string(),
                                        );
                                    });

                                    ui.add_space(10.0);
                                    card_frame().show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("DIAGNOSTICS").color(MUTED).small(),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui.small_button("Copy path").clicked() {
                                                        ui.ctx().copy_text(log_path.clone());
                                                    }
                                                },
                                            );
                                        });
                                        ui.label(
                                            RichText::new(&log_path)
                                                .font(FontId::monospace(10.0))
                                                .color(MUTED),
                                        );
                                    });
                                },
                            );
                        });

                        if let Some(error) = &status.last_error {
                            ui.add_space(10.0);
                            egui::Frame::new()
                                .fill(Color32::from_rgb(48, 22, 28))
                                .stroke(Stroke::new(1.0, RED))
                                .corner_radius(8.0)
                                .inner_margin(10.0)
                                .show(ui, |ui| {
                                    ui.colored_label(RED, format!("Transmission error: {error}"));
                                });
                        }

                        ui.ctx()
                            .request_repaint_after(std::time::Duration::from_millis(100));
                    });
            });
    }
}

const BACKGROUND: Color32 = Color32::from_rgb(13, 17, 16);
const PANEL: Color32 = Color32::from_rgb(27, 33, 31);
const PANEL_ALT: Color32 = Color32::from_rgb(41, 48, 44);
const BORDER: Color32 = Color32::from_rgb(72, 81, 74);
const TEXT: Color32 = Color32::from_rgb(240, 245, 241);
const MUTED: Color32 = Color32::from_rgb(158, 170, 162);
const ACCENT: Color32 = Color32::from_rgb(120, 216, 154);
const ACCENT_DARK: Color32 = Color32::from_rgb(40, 97, 62);
const AMBER: Color32 = Color32::from_rgb(239, 188, 112);
const RED: Color32 = Color32::from_rgb(242, 93, 106);

fn configure_visuals(ui: &mut egui::Ui) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = BACKGROUND;
    visuals.extreme_bg_color = PANEL_ALT;
    visuals.override_text_color = Some(TEXT);
    visuals.selection.bg_fill = ACCENT_DARK;
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.inactive.bg_fill = PANEL_ALT;
    visuals.widgets.inactive.weak_bg_fill = PANEL_ALT;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(46, 57, 51);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(46, 57, 51);
    visuals.widgets.active.bg_fill = ACCENT_DARK;
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, ACCENT);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, MUTED);
    ui.ctx().set_visuals(visuals);
    ui.style_mut().spacing.item_spacing = Vec2::new(8.0, 7.0);
}

fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(14.0)
        .inner_margin(15.0)
}

fn section_heading(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.vertical(|ui| {
        ui.label(
            RichText::new(title)
                .font(FontId::proportional(16.0))
                .strong()
                .color(TEXT),
        );
        ui.label(RichText::new(subtitle).small().color(MUTED));
    });
}

fn section_heading_with_toggle(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    enabled: bool,
) -> bool {
    ui.horizontal(|ui| {
        let text_width = (ui.available_width() - 70.0).max(120.0);
        ui.allocate_ui_with_layout(
            Vec2::new(text_width, 0.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| section_heading(ui, title, subtitle),
        );
        toggle_button(ui, enabled).clicked()
    })
    .inner
}

fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).small().color(MUTED));
}

fn status_pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(PANEL_ALT)
        .stroke(Stroke::new(1.0, color))
        .corner_radius(16.0)
        .inner_margin(egui::Margin::symmetric(12, 5))
        .show(ui, |ui| {
            ui.label(RichText::new(format!("  {text}  ")).color(color).strong());
        });
}

fn toggle_button(ui: &mut egui::Ui, enabled: bool) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(if enabled { "ON" } else { "OFF" }).strong())
            .fill(if enabled { ACCENT_DARK } else { PANEL_ALT })
            .stroke(Stroke::new(1.0, if enabled { ACCENT } else { BORDER }))
            .corner_radius(8.0)
            .min_size(Vec2::new(58.0, 28.0)),
    )
}

fn accent_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).color(TEXT).strong())
            .fill(ACCENT_DARK)
            .stroke(Stroke::new(1.0, ACCENT))
            .corner_radius(8.0),
    )
}

fn url_row(ui: &mut egui::Ui, label: &str, url: &str) {
    ui.horizontal(|ui| {
        ui.add_sized(
            [46.0, 20.0],
            egui::Label::new(RichText::new(label).small().color(MUTED)),
        );
        let url_width = (ui.available_width() - 60.0).max(80.0);
        ui.add_sized(
            [url_width, 20.0],
            egui::Label::new(
                RichText::new(url)
                    .font(FontId::monospace(12.0))
                    .color(Color32::from_rgb(196, 208, 200)),
            )
            .truncate(),
        );
        if ui.small_button("Copy").clicked() {
            ui.ctx().copy_text(url.to_owned());
        }
    });
}

fn summary_strip(ui: &mut egui::Ui, status: &RuntimeStatusSnapshot) {
    card_frame().show(ui, |ui| {
        ui.horizontal(|ui| {
            summary_item(
                ui,
                "WEBSOCKET",
                &format!("{} connected", status.websocket_clients),
                ACCENT,
            );
            ui.separator();
            summary_item(
                ui,
                "OUTPUTS",
                &format!(
                    "{}{}",
                    "Web + WAV / FLAC",
                    if status.packets_sent > 0 {
                        " + VBAN"
                    } else {
                        ""
                    }
                ),
                TEXT,
            );
            ui.separator();
            summary_item(
                ui,
                "QUALITY",
                &if status.frames_dropped == 0 && status.dropped_client_blocks == 0 {
                    "No drops".to_owned()
                } else {
                    format!(
                        "{} input / {} client drops",
                        status.frames_dropped, status.dropped_client_blocks
                    )
                },
                if status.frames_dropped == 0 && status.dropped_client_blocks == 0 {
                    ACCENT
                } else {
                    AMBER
                },
            );
        });
    });
}

fn summary_item(ui: &mut egui::Ui, label: &str, value: &str, color: Color32) {
    ui.vertical(|ui| {
        ui.label(RichText::new(label).small().color(MUTED));
        ui.label(RichText::new(value).strong().color(color));
    });
}

fn metric_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).small().color(MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(value).monospace().color(TEXT));
        });
    });
}

fn render_qr(payload: &str) -> Result<QrRaster, String> {
    let code = qrcode::QrCode::new(payload.as_bytes()).map_err(|error| error.to_string())?;
    let quiet_zone = 4;
    let modules = code.width();
    let width = modules + quiet_zone * 2;
    let mut pixels = vec![255; width * width * 4];
    for y in 0..modules {
        for x in 0..modules {
            if matches!(code[(x, y)], Color::Dark) {
                let pixel = (y + quiet_zone) * width + (x + quiet_zone);
                pixels[pixel * 4..pixel * 4 + 3].fill(0);
            }
        }
    }
    Ok(QrRaster {
        payload: payload.to_owned(),
        width,
        pixels,
    })
}

fn parse_port(value: &str) -> Result<u16, String> {
    let port = value
        .trim()
        .parse::<u16>()
        .map_err(|_| format!("Port '{value}' must be an integer between 1 and 65535"))?;
    if port == 0 {
        return Err("Port must be between 1 and 65535".into());
    }
    Ok(port)
}

fn persisted_or_parameter_port(params: &StudioAudioCasterParams) -> String {
    let persisted = params.http_port_saved.lock().clone();
    if persisted
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .is_some()
    {
        persisted
    } else {
        params.http_port.value().to_string()
    }
}

fn find_lan_ipv4() -> Option<Ipv4Addr> {
    local_ip_address::list_afinet_netifas()
        .ok()?
        .into_iter()
        .filter_map(|(_name, address)| match address {
            IpAddr::V4(ip) if is_private_lan_ipv4(ip) => Some(ip),
            _ => None,
        })
        .next()
}

fn is_private_lan_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback()
        && !ip.is_link_local()
        && (ip.octets()[0] == 10
            || (ip.octets()[0] == 172 && (16..=31).contains(&ip.octets()[1]))
            || (ip.octets()[0] == 192 && ip.octets()[1] == 168))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_detection_excludes_loopback_and_non_private_addresses() {
        assert!(is_private_lan_ipv4(Ipv4Addr::new(192, 168, 1, 10)));
        assert!(!is_private_lan_ipv4(Ipv4Addr::LOCALHOST));
        assert!(!is_private_lan_ipv4(Ipv4Addr::new(169, 254, 1, 2)));
        assert!(!is_private_lan_ipv4(Ipv4Addr::new(8, 8, 8, 8)));
    }

    #[test]
    fn ports_accept_only_valid_network_values() {
        assert_eq!(parse_port("6980").unwrap(), 6980);
        assert!(parse_port("0").is_err());
        assert!(parse_port("70000").is_err());
        assert!(parse_port("not-a-port").is_err());
    }
}
