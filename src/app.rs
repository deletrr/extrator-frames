use crate::extractor::{
    collect_videos_in_folder, detect_gpus, detect_hwaccels, find_ffmpeg_binaries,
    run_extraction_batch, GpuDevice, HwAccel, ProgressEvent, SUPPORTED_EXTENSIONS,
};
use eframe::egui;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtractMode {
    Single,
    Batch,
}

pub struct ExtratorApp {
    mode: ExtractMode,
    single_video: Option<PathBuf>,
    batch_videos: Vec<PathBuf>,
    include_subfolders: bool,
    output_dir: Option<PathBuf>,

    frame_count: u32,
    frame_count_input: String,
    jpeg_quality: u8,
    hwaccel: HwAccel,
    multi_gpu: bool,
    parallel_videos: usize,

    ffmpeg_path: Option<PathBuf>,
    ffprobe_path: Option<PathBuf>,
    detected_hwaccels: Vec<HwAccel>,
    detected_gpus: Vec<GpuDevice>,

    is_running: bool,
    cancel_flag: Arc<AtomicBool>,
    rx: Option<Receiver<ProgressEvent>>,
    completed_count: usize,
    total_count: usize,
    started_at: Option<Instant>,
    status_text: String,
    logs: Vec<String>,
}

impl ExtratorApp {
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let binaries = find_ffmpeg_binaries();
        let (ffmpeg_path, ffprobe_path, detected_hwaccels) = match binaries {
            Some((ff, fp)) => {
                let accels = detect_hwaccels(&ff);
                (Some(ff), Some(fp), accels)
            }
            None => (None, None, Vec::new()),
        };

        let detected_gpus = detect_gpus();
        let multi_gpu = detected_gpus.len() > 1;
        let default_parallel = (num_cpus::get() / 2).clamp(1, 4);

        Self {
            mode: ExtractMode::Single,
            single_video: None,
            batch_videos: Vec::new(),
            include_subfolders: false,
            output_dir: None,
            frame_count: 60,
            frame_count_input: "60".to_string(),
            jpeg_quality: 2,
            hwaccel: HwAccel::Auto,
            multi_gpu,
            parallel_videos: default_parallel,
            ffmpeg_path,
            ffprobe_path,
            detected_hwaccels,
            detected_gpus,
            is_running: false,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            rx: None,
            completed_count: 0,
            total_count: 0,
            started_at: None,
            status_text: "Pronto para extrair frames.".to_string(),
            logs: Vec::new(),
        }
    }

    fn poll_events(&mut self) {
        let mut finished = false;
        if let Some(rx) = &self.rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    ProgressEvent::Log(msg) => {
                        self.logs.push(msg);
                    }
                    ProgressEvent::VideoStarted {
                        index,
                        total,
                        video_name,
                    } => {
                        self.status_text =
                            format!("Processando ({}/{}): {}", index + 1, total, video_name);
                    }
                    ProgressEvent::VideoFinished { .. } => {
                        self.completed_count += 1;
                    }
                    ProgressEvent::BatchCompleted {
                        total,
                        succeeded,
                        failed,
                        cancelled,
                        elapsed,
                    } => {
                        finished = true;
                        self.is_running = false;
                        self.started_at = None;
                        if cancelled {
                            self.status_text = format!(
                                "Cancelado ({}/{} concluídos em {:.2}s).",
                                succeeded,
                                total,
                                elapsed.as_secs_f64()
                            );
                        } else {
                            self.status_text = format!(
                                "Concluído: {} sucesso(s), {} falha(s) em {:.2}s.",
                                succeeded,
                                failed,
                                elapsed.as_secs_f64()
                            );
                        }
                    }
                }
            }
        }
        if finished {
            self.rx = None;
        }
    }

    fn start_extraction(&mut self) {
        let (Some(ffmpeg), Some(ffprobe)) = (self.ffmpeg_path.clone(), self.ffprobe_path.clone())
        else {
            self.logs
                .push("[ERRO] ffmpeg.exe / ffprobe.exe não encontrados.".to_string());
            return;
        };
        let Some(output_dir) = self.output_dir.clone() else {
            self.logs
                .push("[ERRO] Selecione uma pasta de exportação.".to_string());
            return;
        };

        let videos = match self.mode {
            ExtractMode::Single => match self.single_video.clone() {
                Some(v) => vec![v],
                None => {
                    self.logs.push("[ERRO] Selecione um vídeo.".to_string());
                    return;
                }
            },
            ExtractMode::Batch => {
                if self.batch_videos.is_empty() {
                    self.logs
                        .push("[ERRO] Adicione vídeos à lista de lote.".to_string());
                    return;
                }
                self.batch_videos.clone()
            }
        };

        self.logs.clear();
        self.completed_count = 0;
        self.total_count = videos.len();
        self.is_running = true;
        self.started_at = Some(Instant::now());
        self.cancel_flag = Arc::new(AtomicBool::new(false));
        self.status_text = format!("Iniciando extração de {} vídeo(s)...", videos.len());

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);

        let frame_count = self.frame_count.max(1);
        let jpeg_quality = self.jpeg_quality;
        let hwaccel = self.hwaccel;
        let detected = self.detected_hwaccels.clone();
        let multi_gpu = self.multi_gpu;
        let gpus = self.detected_gpus.clone();
        let parallel_videos = if self.mode == ExtractMode::Batch {
            self.parallel_videos
        } else {
            1
        };
        let cancel = Arc::clone(&self.cancel_flag);

        std::thread::spawn(move || {
            run_extraction_batch(
                ffmpeg,
                ffprobe,
                videos,
                output_dir,
                frame_count,
                jpeg_quality,
                hwaccel,
                detected,
                multi_gpu,
                gpus,
                parallel_videos,
                cancel,
                tx,
            );
        });
    }

    fn locate_ffmpeg_manually(&mut self) {
        if let Some(ffmpeg) = rfd::FileDialog::new()
            .set_title("Selecionar ffmpeg.exe")
            .add_filter("Executável", &["exe"])
            .pick_file()
        {
            let ffprobe = ffmpeg
                .parent()
                .map(|p| p.join("ffprobe.exe"))
                .filter(|p| p.is_file());
            if let Some(fp) = ffprobe {
                self.detected_hwaccels = detect_hwaccels(&ffmpeg);
                self.ffmpeg_path = Some(ffmpeg);
                self.ffprobe_path = Some(fp);
                self.logs
                    .push("[INFO] FFmpeg e FFprobe carregados com sucesso.".to_string());
            } else {
                self.logs.push(
                    "[ERRO] ffprobe.exe não encontrado na mesma pasta que ffmpeg.exe.".to_string(),
                );
            }
        }
    }
}

impl eframe::App for ExtratorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events();
        if self.is_running {
            ctx.request_repaint();
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Extrator de Frames (.jpg)");
            ui.add_space(4.0);

            if self.ffmpeg_path.is_none() || self.ffprobe_path.is_none() {
                egui::Frame::none()
                    .fill(egui::Color32::from_rgb(90, 30, 30))
                    .inner_margin(8.0)
                    .rounding(4.0)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.colored_label(
                                egui::Color32::WHITE,
                                "ffmpeg.exe / ffprobe.exe não encontrados no PATH ou na pasta do aplicativo.",
                            );
                            if ui.button("Localizar ffmpeg.exe").clicked() {
                                self.locate_ffmpeg_manually();
                            }
                        });
                    });
                ui.add_space(6.0);
            }

            // Modo
            ui.horizontal(|ui| {
                ui.label("Modo:");
                ui.add_enabled_ui(!self.is_running, |ui| {
                    ui.radio_value(&mut self.mode, ExtractMode::Single, "Vídeo Único");
                    ui.radio_value(&mut self.mode, ExtractMode::Batch, "Extração em Lote");
                });
            });
            ui.separator();

            // Seleção de Entrada
            ui.add_enabled_ui(!self.is_running, |ui| match self.mode {
                ExtractMode::Single => {
                    ui.horizontal(|ui| {
                        if ui.button("Selecionar Vídeo").clicked() {
                            if let Some(file) = rfd::FileDialog::new()
                                .set_title("Selecionar Vídeo")
                                .add_filter("Vídeos", SUPPORTED_EXTENSIONS)
                                .pick_file()
                            {
                                self.single_video = Some(file);
                            }
                        }
                        match &self.single_video {
                            Some(p) => ui.label(p.display().to_string()),
                            None => ui.weak("Nenhum vídeo selecionado"),
                        };
                    });
                }
                ExtractMode::Batch => {
                    ui.horizontal(|ui| {
                        if ui.button("Selecionar Vídeos").clicked() {
                            if let Some(files) = rfd::FileDialog::new()
                                .set_title("Selecionar Vídeos")
                                .add_filter("Vídeos", SUPPORTED_EXTENSIONS)
                                .pick_files()
                            {
                                for f in files {
                                    if !self.batch_videos.contains(&f) {
                                        self.batch_videos.push(f);
                                    }
                                }
                            }
                        }
                        if ui.button("Selecionar Pasta").clicked() {
                            if let Some(folder) = rfd::FileDialog::new()
                                .set_title("Selecionar Pasta com Vídeos")
                                .pick_folder()
                            {
                                let found =
                                    collect_videos_in_folder(&folder, self.include_subfolders);
                                for f in found {
                                    if !self.batch_videos.contains(&f) {
                                        self.batch_videos.push(f);
                                    }
                                }
                            }
                        }
                        if ui.button("Limpar Lista").clicked() {
                            self.batch_videos.clear();
                        }
                        ui.checkbox(&mut self.include_subfolders, "Incluir subpastas");
                    });

                    ui.label(format!("Vídeos na fila: {}", self.batch_videos.len()));
                    egui::ScrollArea::vertical()
                        .id_salt("batch_list")
                        .max_height(95.0)
                        .show(ui, |ui| {
                            for v in &self.batch_videos {
                                ui.small(v.display().to_string());
                            }
                        });
                }
            });

            ui.add_space(4.0);

            // Pasta de Exportação
            ui.add_enabled_ui(!self.is_running, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Selecionar Pasta de Destino").clicked() {
                        if let Some(folder) = rfd::FileDialog::new()
                            .set_title("Selecionar Pasta de Exportação")
                            .pick_folder()
                        {
                            self.output_dir = Some(folder);
                        }
                    }
                    match &self.output_dir {
                        Some(p) => ui.label(p.display().to_string()),
                        None => ui.weak("Nenhuma pasta de destino selecionada"),
                    };
                });
                ui.small("Uma subpasta com o nome resumido de cada vídeo será criada dentro da pasta de destino.");
            });

            ui.separator();

            // Quantidade de Frames
            ui.add_enabled_ui(!self.is_running, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Quantidade de frames:");
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.frame_count_input)
                            .desired_width(70.0)
                            .hint_text("Ex: 45"),
                    );
                    if resp.changed() {
                        self.frame_count_input.retain(|c| c.is_ascii_digit());
                        if let Ok(val) = self.frame_count_input.parse::<u32>() {
                            if val >= 1 {
                                self.frame_count = val;
                            }
                        }
                    }
                    for preset in [10u32, 20, 30, 50, 60, 100, 120, 200, 300] {
                        if ui
                            .selectable_label(self.frame_count == preset, preset.to_string())
                            .clicked()
                        {
                            self.frame_count = preset;
                            self.frame_count_input = preset.to_string();
                        }
                    }
                });

                ui.add_space(4.0);

                // Desempenho e Qualidade
                ui.horizontal(|ui| {
                    ui.label("Aceleração:");
                    egui::ComboBox::from_id_salt("hwaccel_combo")
                        .selected_text(self.hwaccel.label())
                        .show_ui(ui, |ui| {
                            for &accel in HwAccel::ALL {
                                ui.selectable_value(&mut self.hwaccel, accel, accel.label());
                            }
                        });

                    ui.add_space(12.0);
                    ui.label("Qualidade JPG (1=Máx, 15=Compacto):");
                    ui.add(egui::Slider::new(&mut self.jpeg_quality, 1..=15));
                });

                if self.mode == ExtractMode::Batch {
                    ui.horizontal(|ui| {
                        ui.label("Vídeos em paralelo:");
                        ui.add(egui::Slider::new(&mut self.parallel_videos, 1..=8));
                    });
                }

                ui.horizontal(|ui| {
                    let multi_gpu_enabled =
                        self.hwaccel != HwAccel::Cpu && self.detected_gpus.len() > 1;
                    ui.add_enabled(
                        multi_gpu_enabled,
                        egui::Checkbox::new(
                            &mut self.multi_gpu,
                            "Multi-GPU (distribuir entre GPUs)",
                        ),
                    );
                    let gpu_summary = if self.detected_gpus.is_empty() {
                        "Nenhuma GPU detectada".to_string()
                    } else if self.detected_gpus.len() == 1 {
                        format!("1 GPU: {}", self.detected_gpus[0].name)
                    } else {
                        let list: Vec<String> = self
                            .detected_gpus
                            .iter()
                            .map(|g| format!("[{}] {}", g.index, g.name))
                            .collect();
                        format!("GPUs ({}): {}", self.detected_gpus.len(), list.join(" | "))
                    };
                    ui.weak(gpu_summary);
                });
            });

            ui.separator();

            // Ações
            let valid_frame_count = self
                .frame_count_input
                .parse::<u32>()
                .map(|v| v >= 1)
                .unwrap_or(false);
            let can_start = !self.is_running
                && valid_frame_count
                && self.ffmpeg_path.is_some()
                && self.ffprobe_path.is_some()
                && self.output_dir.is_some()
                && match self.mode {
                    ExtractMode::Single => self.single_video.is_some(),
                    ExtractMode::Batch => !self.batch_videos.is_empty(),
                };

            ui.horizontal(|ui| {
                if ui
                    .add_enabled(can_start, egui::Button::new("Extrair Frames"))
                    .clicked()
                {
                    self.start_extraction();
                }

                if self.is_running && ui.button("Cancelar").clicked() {
                    self.cancel_flag.store(true, Ordering::Relaxed);
                    self.status_text = "Cancelando...".to_string();
                }

                if let Some(out) = &self.output_dir {
                    if ui.button("Abrir Pasta de Saída").clicked() {
                        let _ = Command::new("explorer").arg(out).spawn();
                    }
                }
            });

            ui.add_space(6.0);

            // Progresso & Log
            let progress = if self.total_count > 0 {
                self.completed_count as f32 / self.total_count as f32
            } else {
                0.0
            };
            ui.add(
                egui::ProgressBar::new(progress)
                    .show_percentage()
                    .text(&self.status_text),
            );

            if let Some(started) = self.started_at {
                ui.small(format!(
                    "Tempo decorrido: {:.1}s",
                    started.elapsed().as_secs_f64()
                ));
            }

            ui.add_space(4.0);
            ui.label("Log:");
            egui::ScrollArea::vertical()
                .id_salt("log_area")
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in &self.logs {
                        ui.small(line);
                    }
                });
        });
    }
}
