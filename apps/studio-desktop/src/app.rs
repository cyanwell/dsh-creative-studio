use crate::api::{
    self, ApiCall, ApiClient, ApiError, ApiReply, ComfyAction, CredentialProvider, DEFAULT_ORIGIN,
    ImageEditMetadata, ImageGenerationRequest, JobReceipt, Profile, ProfileUpdate, PromptCompileRequest,
    PromptExpandRequest, PromptParseRequest, VideoEdit, VideoProjectCreateRequest,
};
use eframe::egui::{self, Color32, RichText, Stroke, Vec2};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

const BG: Color32 = Color32::from_rgb(20, 24, 21);
const PANEL: Color32 = Color32::from_rgb(28, 34, 30);
const PANEL_ALT: Color32 = Color32::from_rgb(35, 41, 36);
const TEXT: Color32 = Color32::from_rgb(225, 230, 222);
const MUTED: Color32 = Color32::from_rgb(151, 161, 151);
const ACCENT: Color32 = Color32::from_rgb(151, 190, 112);
const OK: Color32 = Color32::from_rgb(133, 194, 144);
const WARN: Color32 = Color32::from_rgb(230, 174, 96);
const ERR: Color32 = Color32::from_rgb(227, 109, 102);
const CORE_API_TOKEN_PREFIX: &str = "studio_";
const CORE_API_TOKEN_SUFFIX_LEN: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Section {
    CloudImage,
    PromptWorkbench,
    ComfyUi,
    Video,
    Profiles,
}

impl Section {
    const ALL: [Self; 5] = [
        Self::CloudImage,
        Self::PromptWorkbench,
        Self::ComfyUi,
        Self::Video,
        Self::Profiles,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::CloudImage => "Cloud Image",
            Self::PromptWorkbench => "Prompt Workbench",
            Self::ComfyUi => "Local ComfyUI",
            Self::Video => "Video Editing",
            Self::Profiles => "Profiles",
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Self::CloudImage => "Image generation and reference editing",
            Self::PromptWorkbench => "Prompt catalogue, parsing and compilation",
            Self::ComfyUi => "Studio-owned local engine and model state",
            Self::Video => "Project timeline, edits and export jobs",
            Self::Profiles => "Named endpoints and per-model capabilities",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageMode {
    Generate,
    Edit,
}

#[derive(Clone)]
struct ResultView {
    tone: Color32,
    status: String,
    body: Option<Value>,
}

struct WorkItem {
    section: Section,
    label: String,
    origin: String,
    call: ApiCall,
}

struct WorkResult {
    section: Section,
    label: String,
    result: Result<ApiReply, ApiError>,
}

struct JobProgress {
    state: String,
    next_poll: Option<Instant>,
    poll_in_flight: bool,
}

struct GeneratedAsset {
    job_id: String,
    asset_id: String,
    media_type: String,
    file_name: String,
    temp_path: PathBuf,
    byte_len: usize,
    is_gif: bool,
    texture: Option<egui::TextureHandle>,
}

struct VolatileCredentialStore(Mutex<Zeroizing<String>>);

#[cfg(windows)]
fn windows_studio_token(account: &str) -> Option<Zeroizing<String>> {
    keyring::Entry::new("dsh-creative-studio", account)
        .ok()?
        .get_password()
        .ok()
        .map(Zeroizing::new)
}

#[cfg(not(windows))]
fn windows_studio_token(_account: &str) -> Option<Zeroizing<String>> {
    None
}

impl VolatileCredentialStore {
    fn new() -> Self {
        Self(Mutex::new(Zeroizing::new(String::new())))
    }

    fn set(&self, token: &str) {
        if let Ok(mut stored) = self.0.lock() {
            *stored = Zeroizing::new(token.to_owned());
        }
    }
}

impl CredentialProvider for VolatileCredentialStore {
    fn pairing_token(&self) -> Option<Zeroizing<String>> {
        let manual = self.0.lock().ok()
            .map(|stored| Zeroizing::new(stored.to_string()))
            .filter(|token| !token.trim().is_empty());
        manual.or_else(|| windows_studio_token("core-admin-token"))
    }
}

pub struct StudioApp {
    selected: Section,
    api_origin: String,
    pairing_token: String,
    pairing_feedback: Option<&'static str>,
    credentials: Arc<VolatileCredentialStore>,
    provider_credential: String,
    work_tx: mpsc::Sender<WorkItem>,
    result_rx: mpsc::Receiver<WorkResult>,
    results: HashMap<String, ResultView>,
    core_state: String,
    core_tone: Color32,
    profiles: Vec<Profile>,
    selected_profile_id: String,
    profile_draft: Profile,
    new_model_id: String,
    model_sizes: HashMap<String, String>,
    model_qualities: HashMap<String, String>,
    model_formats: HashMap<String, String>,
    model_size_tables: HashMap<String, String>,
    model_extra_bodies: HashMap<String, String>,
    invalid_model_json: HashSet<String>,
    image_mode: ImageMode,
    image_model: String,
    image_prompt: String,
    image_size: String,
    image_ratio: String,
    image_tier: String,
    use_custom_size: bool,
    custom_width: u32,
    custom_height: u32,
    image_quality: String,
    image_format: String,
    gif_mode: bool,
    gif_frames: u8,
    gif_duration: u16,
    edit_files: Vec<PathBuf>,
    prompt_folder: Option<PathBuf>,
    prompt_text: String,
    prompt_show_nsfw: bool,
    compile_formats: [bool; 5],
    include_negative: bool,
    expand_nsfw: bool,
    comfy_prompt: String,
    comfy_prompt_id: String,
    comfy_history_in_flight: bool,
    comfy_history_next_poll: Option<Instant>,
    comfy_history_polls_left: u8,
    video_projects: Value,
    video_file: Option<PathBuf>,
    selected_project_id: String,
    new_project_name: String,
    clip_id: String,
    trim_start_ms: u64,
    trim_end_ms: u64,
    split_at_ms: u64,
    reorder_index: usize,
    timeline_zoom: f32,
    export_format: String,
    jobs: HashMap<String, JobProgress>,
    requested_assets: HashSet<String>,
    generated_assets: Vec<GeneratedAsset>,
    save_status: String,
}

impl StudioApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_theme(&cc.egui_ctx);
        let credentials = Arc::new(VolatileCredentialStore::new());
        let worker_credentials: Arc<dyn CredentialProvider> = credentials.clone();
        let (work_tx, work_rx) = mpsc::channel::<WorkItem>();
        let (result_tx, result_rx) = mpsc::channel::<WorkResult>();
        thread::Builder::new()
            .name("studio-api-worker".into())
            .spawn(move || {
                while let Ok(work) = work_rx.recv() {
                    let result = ApiClient::new(&work.origin, worker_credentials.clone())
                        .and_then(|client| client.execute(work.call));
                    let _ = result_tx.send(WorkResult {
                        section: work.section,
                        label: work.label,
                        result,
                    });
                }
            })
            .expect("API worker thread must start");
        let mut app = Self {
            selected: Section::CloudImage,
            api_origin: DEFAULT_ORIGIN.to_owned(),
            pairing_token: String::new(),
            pairing_feedback: None,
            credentials,
            provider_credential: String::new(),
            work_tx,
            result_rx,
            results: HashMap::new(),
            core_state: "Unknown".to_owned(),
            core_tone: WARN,
            profiles: Vec::new(),
            selected_profile_id: String::new(),
            profile_draft: Profile {
                id: "default".to_owned(),
                label: "Default profile".to_owned(),
                ..Profile::default()
            },
            new_model_id: String::new(),
            model_sizes: HashMap::new(),
            model_qualities: HashMap::new(),
            model_formats: HashMap::new(),
            model_size_tables: HashMap::new(),
            model_extra_bodies: HashMap::new(),
            invalid_model_json: HashSet::new(),
            image_mode: ImageMode::Generate,
            image_model: String::new(),
            image_prompt: String::new(),
            image_size: String::new(),
            image_ratio: String::new(),
            image_tier: String::new(),
            use_custom_size: false,
            custom_width: 1024,
            custom_height: 1024,
            image_quality: String::new(),
            image_format: String::new(),
            gif_mode: false,
            gif_frames: 9,
            gif_duration: 200,
            edit_files: Vec::new(),
            prompt_folder: None,
            prompt_text: String::new(),
            prompt_show_nsfw: false,
            compile_formats: [true, true, true, true, true],
            include_negative: true,
            expand_nsfw: false,
            comfy_prompt: String::new(),
            comfy_prompt_id: String::new(),
            comfy_history_in_flight: false,
            comfy_history_next_poll: None,
            comfy_history_polls_left: 0,
            video_projects: Value::Null,
            video_file: None,
            selected_project_id: String::new(),
            new_project_name: String::new(),
            clip_id: String::new(),
            trim_start_ms: 0,
            trim_end_ms: 5000,
            split_at_ms: 2500,
            reorder_index: 0,
            timeline_zoom: 1.0,
            export_format: "mp4".to_owned(),
            jobs: HashMap::new(),
            requested_assets: HashSet::new(),
            generated_assets: Vec::new(),
            save_status: String::new(),
        };
        app.refresh_all();
        app
    }

    fn queue(&self, section: Section, label: &str, call: ApiCall) {
        let _ = self.work_tx.send(WorkItem {
            section,
            label: label.to_owned(),
            origin: self.api_origin.clone(),
            call,
        });
    }

    fn refresh_all(&self) {
        self.queue(Section::CloudImage, "health", ApiCall::Health);
        self.queue(Section::Profiles, "capabilities", ApiCall::Capabilities);
        self.queue(Section::Profiles, "profiles", ApiCall::Profiles);
        self.queue(
            Section::PromptWorkbench,
            "prompt_catalog",
            ApiCall::PromptCatalog,
        );
        self.queue(Section::ComfyUi, "comfy_status", ApiCall::ComfyStatus);
        self.queue(Section::Video, "video_projects", ApiCall::VideoProjects);
    }

    fn poll_results(&mut self, ctx: &egui::Context) {
        while let Ok(result) = self.result_rx.try_recv() {
            self.accept_result(ctx, result);
        }
        self.queue_due_job_polls();
        self.queue_due_comfy_history();
    }

    fn queue_due_comfy_history(&mut self) {
        let due = self.comfy_history_next_poll.is_some_and(|time| time <= Instant::now());
        if !due || self.comfy_history_in_flight || self.comfy_history_polls_left == 0 || self.comfy_prompt_id.is_empty() {
            return;
        }
        self.comfy_history_next_poll = None;
        self.comfy_history_polls_left -= 1;
        self.comfy_history_in_flight = true;
        self.queue(Section::ComfyUi, "comfy_history", ApiCall::ComfyHistory { prompt_id: self.comfy_prompt_id.clone() });
    }

    fn queue_due_job_polls(&mut self) {
        let now = Instant::now();
        let due: Vec<String> = self
            .jobs
            .iter()
            .filter(|(_, job)| !job.poll_in_flight && job.next_poll.is_some_and(|time| time <= now))
            .map(|(job_id, _)| job_id.clone())
            .collect();
        for job_id in due {
            if let Some(job) = self.jobs.get_mut(&job_id) {
                job.poll_in_flight = true;
                job.next_poll = None;
            }
            self.queue(
                Section::CloudImage,
                &format!("job_status:{job_id}"),
                ApiCall::JobStatus { job_id },
            );
        }
    }

    fn accept_result(&mut self, ctx: &egui::Context, result: WorkResult) {
        let label = result.label;
        match result.result {
            Err(error) => {
                if label == "health" {
                    self.core_state = error.message.clone();
                    self.core_tone = ERR;
                }
                if let Some(job_id) = label.strip_prefix("job_status:") {
                    if let Some(job) = self.jobs.get_mut(job_id) {
                        job.poll_in_flight = false;
                        job.next_poll = Some(Instant::now() + Duration::from_secs(3));
                    }
                }
                if let Some(asset_key) = label.strip_prefix("asset_download:") {
                    self.requested_assets.remove(asset_key);
                }
                if label == "comfy_history" {
                    self.comfy_history_in_flight = false;
                    self.comfy_history_next_poll = (self.comfy_history_polls_left > 0)
                        .then(|| Instant::now() + Duration::from_secs(3));
                }
                self.results.insert(
                    label,
                    ResultView {
                        tone: ERR,
                        status: error.to_string(),
                        body: None,
                    },
                );
            }
            Ok(mut reply) => {
                let (tone, status) = response_status(&reply);
                if tone == ERR {
                    if let Some(asset_key) = label.strip_prefix("asset_download:") {
                        self.requested_assets.remove(asset_key);
                    }
                }
                if let Some(job_id) = label.strip_prefix("job_status:") {
                    if let Some(receipt) = api::decode_job_receipt(&reply) {
                        self.accept_job_receipt(receipt);
                    } else if let Some(job) = self.jobs.get_mut(job_id) {
                        job.poll_in_flight = false;
                        job.next_poll = (reply.http_status < 400)
                            .then(|| Instant::now() + Duration::from_secs(3));
                    }
                } else if let Some(receipt) = api::decode_job_receipt(&reply) {
                    self.accept_job_receipt(receipt);
                }
                if let Some(mut asset) = reply.downloaded_asset.take() {
                    let texture = asset.preview.take().map(|preview| {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            [preview.width, preview.height],
                            &preview.rgba,
                        );
                        ctx.load_texture(
                            format!("asset_{}", asset.asset_id),
                            image,
                            egui::TextureOptions::LINEAR,
                        )
                    });
                    self.generated_assets.push(GeneratedAsset {
                        job_id: asset.job_id,
                        asset_id: asset.asset_id,
                        media_type: asset.media_type,
                        file_name: asset.file_name,
                        temp_path: asset.temp_path,
                        byte_len: asset.byte_len,
                        is_gif: asset.is_gif,
                        texture,
                    });
                }
                if label == "comfy_generate" && reply.http_status < 400 {
                    if let Some(prompt_id) = api::response_data(&reply)
                        .get("promptId")
                        .and_then(Value::as_str)
                        .filter(|id| valid_comfy_prompt_id(id))
                    {
                        self.comfy_prompt_id = prompt_id.to_owned();
                        self.comfy_history_polls_left = 30;
                        self.comfy_history_next_poll = Some(Instant::now() + Duration::from_secs(1));
                    }
                }
                if label == "comfy_history" {
                    self.comfy_history_in_flight = false;
                    let state = api::response_data(&reply).get("state").and_then(Value::as_str).unwrap_or("unknown");
                    let terminal = matches!(state, "succeeded" | "failed" | "completed");
                    self.comfy_history_next_poll = (reply.http_status < 400 && !terminal && self.comfy_history_polls_left > 0)
                        .then(|| Instant::now() + Duration::from_secs(2));
                    if reply.http_status >= 400 || terminal || self.comfy_history_polls_left == 0 {
                        self.comfy_history_polls_left = 0;
                    }
                }
                if label == "video_upload" && reply.http_status < 400 {
                    self.video_file = None;
                    if let Some(media_id) = api::response_data(&reply).get("mediaId").and_then(Value::as_str) {
                        if !media_id.is_empty() && !self.selected_project_id.is_empty() {
                            self.queue(Section::Video, "video_clip_attach", ApiCall::VideoAddClip {
                                project_id: self.selected_project_id.clone(),
                                media_id: media_id.to_owned(),
                            });
                        }
                    }
                }
                if label == "video_create" && reply.http_status < 400 {
                    if let Some(id) = api::response_data(&reply).get("id").and_then(Value::as_str) {
                        self.selected_project_id = id.to_owned();
                    }
                }
                if reply.http_status < 400 && tone != ERR {
                    match label.as_str() {
                        "profile_save" | "provider_credential_save" | "provider_credential_clear" => {
                            self.queue(Section::Profiles, "profiles", ApiCall::Profiles);
                        }
                        "video_create" | "video_edit" | "video_clip_attach" => {
                            self.queue(Section::Video, "video_projects", ApiCall::VideoProjects);
                        }
                        _ => {}
                    }
                }
                if label == "health" {
                    let data = api::response_data(&reply);
                    if reply.http_status >= 400 || data.get("error").is_some() {
                        self.core_state = status.clone();
                        self.core_tone = ERR;
                    } else if let Some(ready) = data.get("ready").and_then(Value::as_bool) {
                        self.core_state = if ready { "Ready" } else { "Not ready" }.to_owned();
                        self.core_tone = if ready { OK } else { WARN };
                    } else {
                        self.core_state = "Online · readiness unknown".to_owned();
                        self.core_tone = WARN;
                    }
                }
                if label == "profiles" && reply.http_status < 400 {
                    if let Some(profiles) = decode_profiles(&reply.body) {
                        self.profiles = profiles;
                        if let Some(profile) = self.profiles.iter().find(|profile| profile.id == self.selected_profile_id) {
                            self.profile_draft.credential_configured = profile.credential_configured;
                        }
                        if self.selected_profile_id.is_empty() {
                            if let Some(profile) = self.profiles.first() {
                                self.selected_profile_id = profile.id.clone();
                                self.profile_draft = profile.clone();
                                self.image_model = profile.model.clone();
                            }
                        }
                    }
                }
                if label == "video_projects" && reply.http_status < 400 {
                    self.video_projects = reply.body.clone();
                    if self.selected_project_id.is_empty() {
                        if let Some((id, _)) = project_rows(&self.video_projects).first() {
                            self.selected_project_id = id.clone();
                        }
                    }
                }
                self.results.insert(
                    label,
                    ResultView {
                        tone,
                        status,
                        body: Some(reply.body),
                    },
                );
            }
        }
        let _ = result.section;
    }

    fn accept_job_receipt(&mut self, receipt: JobReceipt) {
        let job_id = receipt.job_id;
        let terminal = is_terminal_job_state(&receipt.state);
        let job = self.jobs.entry(job_id.clone()).or_insert(JobProgress {
            state: receipt.state.clone(),
            next_poll: None,
            poll_in_flight: false,
        });
        job.state = receipt.state;
        job.poll_in_flight = false;
        job.next_poll = (!terminal).then(|| Instant::now() + Duration::from_secs(1));
        for artifact in receipt.artifacts {
            if artifact.asset_id.is_empty() {
                continue;
            }
            let key = format!("{job_id}:{}", artifact.asset_id);
            if self.requested_assets.insert(key) {
                self.queue(
                    Section::CloudImage,
                    &format!("asset_download:{job_id}:{}", artifact.asset_id),
                    ApiCall::DownloadAsset {
                        job_id: job_id.clone(),
                        asset_id: artifact.asset_id,
                    },
                );
            }
        }
    }

    fn active_profile(&self) -> Profile {
        self.profiles
            .iter()
            .find(|p| p.id == self.selected_profile_id)
            .cloned()
            .unwrap_or_else(|| self.profile_draft.clone())
    }

    fn profile_selector(&mut self, ui: &mut egui::Ui, id: &'static str) {
        let selected = self
            .profiles
            .iter()
            .find(|p| p.id == self.selected_profile_id)
            .map(|p| format!("{} · {}", p.label, p.id))
            .unwrap_or_else(|| {
                if self.selected_profile_id.is_empty() {
                    "No profile loaded".to_owned()
                } else {
                    self.selected_profile_id.clone()
                }
            });
        egui::ComboBox::from_id_salt(id)
            .selected_text(selected)
            .show_ui(ui, |ui| {
                for profile in &self.profiles {
                    let label = format!("{} · {}", profile.label, profile.id);
                    if ui
                        .selectable_label(self.selected_profile_id == profile.id, label)
                        .clicked()
                    {
                        self.selected_profile_id = profile.id.clone();
                        self.image_model = profile.model.clone();
                        self.image_size.clear();
                        self.image_ratio.clear();
                        self.image_tier.clear();
                        self.use_custom_size = false;
                        self.image_quality.clear();
                        self.image_format.clear();
                        self.gif_mode = false;
                    }
                }
                if self.profiles.is_empty() {
                    ui.label(RichText::new("Load profiles from Core first").color(MUTED));
                }
            });
    }

    fn draw_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar")
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("STUDIO").strong().color(ACCENT).size(15.0));
                    ui.separator();
                    ui.label(RichText::new("API").color(MUTED));
                    ui.add_sized(
                        [255.0, 28.0],
                        egui::TextEdit::singleline(&mut self.api_origin),
                    );
                    ui.label(RichText::new("CORE API").color(MUTED));
                    let token_field = egui::TextEdit::singleline(&mut self.pairing_token)
                        .password(true)
                        .hint_text("memory override; keyring fallback")
                        .desired_width(210.0);
                    if ui.add(token_field).changed() {
                        self.credentials.set(&self.pairing_token);
                    }
                    if ui.small_button("Clear").clicked() {
                        self.pairing_token.zeroize();
                        self.credentials.set("");
                    }
                    ui.separator();
                    ui.label(
                        RichText::new(&self.core_state)
                            .strong()
                            .color(self.core_tone),
                    );
                    if ui.button("Refresh").clicked() {
                        self.refresh_all();
                    }
                });
            });
    }

    fn draw_navigation(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("navigation")
            .resizable(false)
            .exact_width(208.0)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(24, 29, 26))
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.label(RichText::new("WORKBENCH").size(11.0).strong().color(MUTED));
                ui.add_space(8.0);
                for section in Section::ALL {
                    let selected = self.selected == section;
                    let response = ui.add_sized(
                        [184.0, 38.0],
                        egui::Button::new(
                            RichText::new(section.title())
                                .color(if selected { TEXT } else { MUTED })
                                .strong(),
                        )
                        .fill(if selected {
                            PANEL_ALT
                        } else {
                            Color32::TRANSPARENT
                        })
                        .stroke(if selected {
                            Stroke::new(1.0, ACCENT)
                        } else {
                            Stroke::NONE
                        }),
                    );
                    if response.clicked() {
                        self.selected = section;
                    }
                    ui.add_space(3.0);
                }
                ui.add_space(18.0);
                ui.separator();
                ui.label(RichText::new("CORE").size(11.0).strong().color(MUTED));
                ui.add_space(5.0);
                ui.label(RichText::new(&self.core_state).color(self.core_tone));
                let mut job_rows: Vec<(String, String, bool, bool)> = self
                    .jobs
                    .iter()
                    .map(|(id, job)| {
                        (
                            id.clone(),
                            job.state.clone(),
                            job.poll_in_flight,
                            job.next_poll.is_some(),
                        )
                    })
                    .collect();
                job_rows.sort_by(|a, b| a.0.cmp(&b.0));
                if !job_rows.is_empty() {
                    ui.add_space(12.0);
                    ui.label(RichText::new("IMAGE JOBS").size(11.0).strong().color(MUTED));
                    for (job_id, state, poll_in_flight, scheduled) in job_rows {
                        let short_id: String = job_id.chars().take(8).collect();
                        ui.label(RichText::new(format!("{state} · {short_id}")).monospace().small().color(if is_terminal_job_state(&state) { OK } else { WARN }));
                        if !is_terminal_job_state(&state)
                            && !poll_in_flight
                            && !scheduled
                            && ui.small_button("Poll now").clicked()
                        {
                            if let Some(job) = self.jobs.get_mut(&job_id) {
                                job.poll_in_flight = true;
                                job.next_poll = None;
                            }
                            self.queue(
                                Section::CloudImage,
                                &format!("job_status:{job_id}"),
                                ApiCall::JobStatus { job_id },
                            );
                        }
                    }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.label(
                        RichText::new("Provider credentials remain Core-owned.")
                            .small()
                            .color(MUTED),
                    );
                    ui.label(
                        RichText::new("No DSH runtime dependency")
                            .small()
                            .color(MUTED),
                    );
                });
            });
    }

    fn draw_content(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(22, 18)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.heading(RichText::new(self.selected.title()).color(TEXT));
                                ui.label(RichText::new(self.selected.subtitle()).color(MUTED));
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new("Native · eframe/egui").color(ACCENT).small(),
                                    );
                                },
                            );
                        });
                        ui.add_space(16.0);
                        ui.separator();
                        ui.add_space(12.0);
                        match self.selected {
                            Section::CloudImage => self.draw_cloud_image(ui),
                            Section::PromptWorkbench => self.draw_prompt_workbench(ui),
                            Section::ComfyUi => self.draw_comfy(ui),
                            Section::Video => self.draw_video(ui),
                            Section::Profiles => self.draw_profiles(ui),
                        }
                    });
            });
    }

    fn draw_cloud_image(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .selectable_label(self.image_mode == ImageMode::Generate, "Generate")
                .clicked()
            {
                self.image_mode = ImageMode::Generate;
            }
            if ui
                .selectable_label(self.image_mode == ImageMode::Edit, "Edit")
                .clicked()
            {
                self.image_mode = ImageMode::Edit;
            }
            ui.separator();
            ui.label(RichText::new("Profile").color(MUTED));
            self.profile_selector(ui, "image_profile");
            ui.label(RichText::new("Model").color(MUTED));
            self.draw_image_model_selector(ui);
        });
        let profile = self.active_profile();
        let model = if self.image_model.is_empty() {
            profile.model.clone()
        } else {
            self.image_model.clone()
        };
        let caps = profile.models.get(&model).cloned().unwrap_or_default();
        if !caps.gif_support {
            self.gif_mode = false;
        }
        ui.add_space(12.0);
        self.draw_size_capabilities(ui, self.image_mode == ImageMode::Generate);
        ui.add_space(12.0);
        ui.label(RichText::new("Prompt").strong());
        ui.add(
            egui::TextEdit::multiline(&mut self.image_prompt)
                .desired_rows(6)
                .hint_text("Describe the image request"),
        );
        ui.add_space(12.0);
        if self.image_mode == ImageMode::Generate {
            ui.horizontal(|ui| {
                ui.add_enabled(caps.gif_support, egui::Checkbox::new(&mut self.gif_mode, "GIF output"));
                if self.gif_mode {
                    ui.label("Frames");
                    ui.add(egui::DragValue::new(&mut self.gif_frames).range(2..=16));
                    ui.label("Duration ms");
                    ui.add(
                        egui::Slider::new(&mut self.gif_duration, 20..=2000)
                            .step_by(10.0),
                    );
                }
                if ui.button("Generate image").clicked() {
                    let size = self.current_size(&profile, &model);
                    let request = ImageGenerationRequest {
                        profile_id: self.selected_profile_id.clone(),
                        model: model.clone(),
                        prompt: self.image_prompt.clone(),
                        size,
                        quality: self.selected_quality(&profile, &model, &caps),
                        output_format: if self.gif_mode {
                            Some("gif".to_owned())
                        } else {
                            self.selected_output_format(&profile, &model, &caps)
                        },
                        frame_count: self.gif_mode.then_some(self.gif_frames),
                        frame_duration_ms: self.gif_mode.then_some(self.gif_duration),
                        extra_body: caps.extra_body,
                    };
                    self.queue(
                        Section::CloudImage,
                        "image_generate",
                        ApiCall::GenerateImage(request),
                    );
                }
            });
            ui.label(RichText::new("Core validates model size and GIF capability. A queued job is not a completed image.").small().color(MUTED));
            self.draw_result(ui, "image_generate");
        } else {
            ui.horizontal(|ui| {
                if ui.button("Add reference images").clicked() {
                    if let Some(files) = rfd::FileDialog::new()
                        .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                        .pick_files()
                    {
                        self.edit_files = files;
                    }
                }
                if ui.button("Clear references").clicked() {
                    self.edit_files.clear();
                }
                ui.label(RichText::new(format!("{} selected", self.edit_files.len())).color(MUTED));
            });
            for path in &self.edit_files {
                ui.label(
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("reference image"),
                );
            }
            ui.horizontal(|ui| {
                if ui.button("Edit image").clicked() {
                    let profile = self.active_profile();
                    let model_name = if self.image_model.is_empty() {
                        profile.model.clone()
                    } else {
                        self.image_model.clone()
                    };
                    let caps = profile.models.get(&model_name).cloned().unwrap_or_default();
                    let model = nonempty(&model_name);
                    let metadata = ImageEditMetadata {
                        profile_id: self.selected_profile_id.clone(),
                        model,
                        prompt: self.image_prompt.clone(),
                        size: Some(self.current_size(&profile, &model_name)),
                        quality: self.selected_quality(&profile, &model_name, &caps),
                        output_format: self.selected_output_format(&profile, &model_name, &caps),
                        extra_body: caps.extra_body,
                    };
                    self.queue(
                        Section::CloudImage,
                        "image_edit",
                        ApiCall::EditImage {
                            metadata,
                            files: self.edit_files.clone(),
                        },
                    );
                }
            });
            ui.label(RichText::new("Reference images are sent as multipart data; local paths are not displayed in request results.").small().color(MUTED));
            self.draw_result(ui, "image_edit");
        }
        self.draw_generated_assets(ui);
    }

    fn draw_image_model_selector(&mut self, ui: &mut egui::Ui) {
        let profile = self.active_profile();
        let options: Vec<String> = profile.models.keys().cloned().collect();
        if options.is_empty() {
            ui.add_sized(
                [190.0, 26.0],
                egui::TextEdit::singleline(&mut self.image_model).hint_text("model"),
            );
        } else {
            egui::ComboBox::from_id_salt("image_model")
                .selected_text(if self.image_model.is_empty() {
                    profile.model.clone()
                } else {
                    self.image_model.clone()
                })
                .show_ui(ui, |ui| {
                    for model in options {
                        if ui
                            .selectable_label(self.image_model == model, model.clone())
                            .clicked()
                        {
                            self.image_model = model;
                            self.image_size.clear();
                            self.image_ratio.clear();
                            self.image_tier.clear();
                            self.use_custom_size = false;
                            self.image_quality.clear();
                            self.image_format.clear();
                            self.gif_mode = false;
                        }
                    }
                });
        }
    }

    fn current_size(&self, profile: &Profile, model: &str) -> String {
        if self.use_custom_size {
            return format!("{}x{}", self.custom_width, self.custom_height);
        }
        if !self.image_size.is_empty() {
            return self.image_size.clone();
        }
        let caps = profile.models.get(model).cloned().unwrap_or_default();
        effective_size_table(profile, model, &caps)
            .values()
            .find_map(|tiers| tiers.values().next().cloned())
            .or_else(|| caps.sizes.first().cloned())
            .unwrap_or_default()
    }

    fn selected_quality(&self, profile: &Profile, model: &str, caps: &api::ModelCapabilities) -> Option<String> {
        nonempty(&self.image_quality).or_else(|| {
            caps.qualities
                .iter()
                .find(|quality| quality.eq_ignore_ascii_case("auto"))
                .cloned()
                .or_else(|| caps.qualities.first().cloned())
                .or_else(|| provider_default_quality(profile, model))
        })
    }

    fn selected_output_format(&self, profile: &Profile, model: &str, caps: &api::ModelCapabilities) -> Option<String> {
        nonempty(&self.image_format).or_else(|| {
            caps.output_formats
                .iter()
                .find(|format| format.eq_ignore_ascii_case("png"))
                .cloned()
                .or_else(|| caps.output_formats.first().cloned())
                .or_else(|| provider_default_format(profile, model))
        })
    }

    fn draw_size_capabilities(&mut self, ui: &mut egui::Ui, include_gif: bool) {
        let profile = self.active_profile();
        let model = if self.image_model.is_empty() {
            profile.model.clone()
        } else {
            self.image_model.clone()
        };
        let caps = profile.models.get(&model).cloned().unwrap_or_default();
        let table = effective_size_table(&profile, &model, &caps);
        let ratios: Vec<String> = table.keys().cloned().collect();
        if let Some(first_ratio) = ratios.first() {
            if !table.contains_key(&self.image_ratio) {
                self.image_ratio = first_ratio.clone();
            }
            let tiers = table.get(&self.image_ratio).expect("ratio selected from table");
            if !tiers.contains_key(&self.image_tier) {
                self.image_tier = tiers.keys().next().cloned().unwrap_or_default();
            }
        }
        if !caps.supports_custom_size {
            self.use_custom_size = false;
        }
        let selected_quality = self.selected_quality(&profile, &model, &caps);
        let selected_format = self.selected_output_format(&profile, &model, &caps);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Size").color(MUTED));
            if !ratios.is_empty() {
                egui::ComboBox::from_id_salt("image_ratio")
                    .selected_text(&self.image_ratio)
                    .show_ui(ui, |ui| {
                        for ratio in &ratios {
                            if ui.selectable_label(self.image_ratio == *ratio, ratio).clicked() {
                                self.image_ratio = ratio.clone();
                                self.image_tier.clear();
                            }
                        }
                    });
                let tiers = table.get(&self.image_ratio).cloned().unwrap_or_default();
                if !tiers.contains_key(&self.image_tier) {
                    self.image_tier = tiers.keys().next().cloned().unwrap_or_default();
                }
                egui::ComboBox::from_id_salt("image_tier")
                    .selected_text(if self.image_tier.is_empty() { "No tier".into() } else { self.image_tier.clone() })
                    .show_ui(ui, |ui| {
                        for tier in tiers.keys() {
                            if ui.selectable_label(self.image_tier == *tier, tier).clicked() {
                                self.image_tier = tier.clone();
                            }
                        }
                    });
                if let Some(size) = table.get(&self.image_ratio).and_then(|tiers| tiers.get(&self.image_tier)) {
                    self.image_size = size.clone();
                }
                ui.label(RichText::new(&self.image_size).monospace().color(ACCENT));
            } else if !caps.sizes.is_empty() {
                egui::ComboBox::from_id_salt("image_size")
                    .selected_text(if self.use_custom_size { "Custom".into() } else if self.image_size.is_empty() { caps.sizes[0].clone() } else { self.image_size.clone() })
                    .show_ui(ui, |ui| {
                        for size in &caps.sizes {
                            if ui.selectable_label(!self.use_custom_size && self.image_size == *size, size).clicked() {
                                self.use_custom_size = false;
                                self.image_size = size.clone();
                            }
                        }
                    });
            } else {
                ui.label(RichText::new("No advertised sizes").color(WARN));
            }
            if caps.supports_custom_size {
                ui.checkbox(&mut self.use_custom_size, "Custom");
            }
            if self.use_custom_size {
                ui.add(egui::DragValue::new(&mut self.custom_width).range(1..=16384).prefix("W "));
                ui.add(egui::DragValue::new(&mut self.custom_height).range(1..=16384).prefix("H "));
                ui.label(RichText::new(format!("{}x{}", self.custom_width, self.custom_height)).monospace().color(ACCENT));
            }
            ui.label(RichText::new("Quality").color(MUTED));
            if caps.qualities.is_empty() {
                ui.add_sized(
                    [120.0, 26.0],
                    egui::TextEdit::singleline(&mut self.image_quality)
                        .hint_text(selected_quality.as_deref().map(|v| format!("Provider default · {v}")).unwrap_or_else(|| "Provider default".into())),
                );
            } else {
                egui::ComboBox::from_id_salt("image_quality")
                    .selected_text(selected_quality.as_deref().unwrap_or("Provider default"))
                    .show_ui(ui, |ui| {
                        for quality in &caps.qualities {
                            if ui.selectable_label(self.image_quality == *quality, quality).clicked() {
                                self.image_quality = quality.clone();
                            }
                        }
                    });
            }
            ui.label(RichText::new("Format").color(MUTED));
            if caps.output_formats.is_empty() {
                ui.add_sized(
                    [110.0, 26.0],
                    egui::TextEdit::singleline(&mut self.image_format)
                        .hint_text(selected_format.as_deref().map(|v| format!("Provider default · {v}")).unwrap_or_else(|| "Provider default".into())),
                );
            } else {
                egui::ComboBox::from_id_salt("image_format")
                    .selected_text(selected_format.as_deref().unwrap_or("Provider default"))
                    .show_ui(ui, |ui| {
                        for format in &caps.output_formats {
                            if ui.selectable_label(self.image_format == *format, format).clicked() {
                                self.image_format = format.clone();
                            }
                        }
                    });
            }
            if include_gif && !caps.gif_support {
                ui.label(RichText::new("GIF unavailable").color(WARN));
            }
            if self.image_mode == ImageMode::Edit && !caps.edit_support {
                ui.label(RichText::new("Edit not advertised for this model").color(WARN));
            }
        });
        if self.use_custom_size {
            ui.label(RichText::new("Custom dimensions are sent literally; Core validates the selected model capability.").small().color(MUTED));
        }
    }

    fn draw_prompt_workbench(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Import catalogue folder").clicked() {
                if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                    self.prompt_folder = Some(folder);
                }
            }
            ui.label(
                RichText::new(
                    self.prompt_folder
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .and_then(|n| n.to_str())
                        .unwrap_or("No folder selected"),
                )
                .color(MUTED),
            );
            if ui.button("Refresh catalogue").clicked() {
                self.queue(
                    Section::PromptWorkbench,
                    "prompt_catalog",
                    ApiCall::PromptCatalog,
                );
            }
            if ui.button("Import").clicked() {
                if let Some(folder) = &self.prompt_folder {
                    self.queue(
                        Section::PromptWorkbench,
                        "prompt_import",
                        ApiCall::PromptImport {
                            folder: folder.clone(),
                        },
                    );
                }
            }
            ui.checkbox(&mut self.prompt_show_nsfw, "Show NSFW matches");
        });
        self.draw_result(ui, "prompt_catalog");
        self.draw_result(ui, "prompt_import");
        ui.add_space(10.0);
        ui.label(RichText::new("Prompt draft").strong());
        ui.add(
            egui::TextEdit::multiline(&mut self.prompt_text)
                .desired_rows(8)
                .hint_text("Enter tags or a prompt draft"),
        );
        ui.horizontal(|ui| {
            if ui.button("Parse tags").clicked() {
                self.queue(
                    Section::PromptWorkbench,
                    "prompt_parse",
                    ApiCall::PromptParse(PromptParseRequest {
                        text: self.prompt_text.clone(),
                        show_nsfw: self.prompt_show_nsfw,
                    }),
                );
            }
            ui.separator();
            for (idx, name) in ["MOSS", "WAI", "Pony", "Animagine", "Krea"]
                .iter()
                .enumerate()
            {
                ui.checkbox(&mut self.compile_formats[idx], *name);
            }
            ui.checkbox(&mut self.include_negative, "Include negative");
            if ui.button("Compile").clicked() {
                let formats = ["moss", "wai", "pony", "animagine", "krea"]
                    .iter()
                    .zip(self.compile_formats.iter())
                    .filter_map(|(name, enabled)| enabled.then_some((*name).to_owned()))
                    .collect();
                self.queue(
                    Section::PromptWorkbench,
                    "prompt_compile",
                    ApiCall::PromptCompile(PromptCompileRequest {
                        draft: self.prompt_text.clone(),
                        formats,
                        include_negative: self.include_negative,
                    }),
                );
            }
        });
        ui.horizontal(|ui| {
            self.profile_selector(ui, "expand_profile");
            let profile = self.active_profile();
            ui.label(
                RichText::new(format!(
                    "Text model: {}",
                    profile
                        .text_model
                        .as_deref()
                        .filter(|value| !value.trim().is_empty())
                        .unwrap_or("provider default")
                ))
                .color(MUTED),
            );
            ui.checkbox(&mut self.expand_nsfw, "NSFW expansion");
            if ui.button("Expand with text model").clicked() {
                self.queue(
                    Section::PromptWorkbench,
                    "prompt_expand",
                    ApiCall::PromptExpand(PromptExpandRequest {
                        profile_id: self.selected_profile_id.clone(),
                        text_model: profile.text_model.as_deref().and_then(nonempty),
                        prompt: self.prompt_text.clone(),
                        nsfw: self.expand_nsfw,
                    }),
                );
            }
        });
        ui.label(RichText::new("Expansion calls the Core-selected text model; template fallback is reported by Core.").small().color(MUTED));
        self.draw_result(ui, "prompt_parse");
        self.draw_result(ui, "prompt_compile");
        self.draw_result(ui, "prompt_expand");
    }

    fn draw_comfy(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Refresh status").clicked() {
                self.queue(Section::ComfyUi, "comfy_status", ApiCall::ComfyStatus);
            }
            ui.separator();
            for (label, action) in [
                ("Start", ComfyAction::Start),
                ("Idle", ComfyAction::Idle),
                ("Stop", ComfyAction::Stop),
            ] {
                if ui.button(label).clicked() {
                    self.queue(
                        Section::ComfyUi,
                        "comfy_action",
                        ApiCall::ComfyAction { action },
                    );
                }
            }
            if ui.button("Model / capability state").clicked() {
                self.queue(Section::Profiles, "capabilities", ApiCall::Capabilities);
            }
        });
        self.draw_result(ui, "comfy_status");
        self.draw_result(ui, "comfy_action");
        self.draw_result(ui, "capabilities");
        ui.add_space(14.0);
        ui.label(RichText::new("Local generation").strong());
        ui.add(
            egui::TextEdit::multiline(&mut self.comfy_prompt)
                .desired_rows(5)
                .hint_text("Prompt for the configured ComfyUI workflow"),
        );
        if ui.button("Queue ComfyUI generation").clicked() {
            self.queue(
                Section::ComfyUi,
                "comfy_generate",
                ApiCall::ComfyGenerate(api::ComfyGenerateRequest {
                    prompt: self.comfy_prompt.clone(),
                    workflow: None,
                }),
            );
        }
        self.draw_result(ui, "comfy_generate");
        ui.horizontal(|ui| {
            ui.label("Prompt ID");
            ui.add_sized([310.0, 26.0], egui::TextEdit::singleline(&mut self.comfy_prompt_id));
            if ui.add_enabled(!self.comfy_prompt_id.is_empty() && !self.comfy_history_in_flight, egui::Button::new("Check history")).clicked() {
                self.comfy_history_polls_left = 1;
                self.comfy_history_next_poll = Some(Instant::now());
            }
            if self.comfy_history_in_flight {
                ui.label(RichText::new("Polling").color(WARN));
            }
        });
        self.draw_result(ui, "comfy_history");
    }

    fn draw_video(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Refresh projects").clicked() {
                self.queue(Section::Video, "video_projects", ApiCall::VideoProjects);
            }
            ui.separator();
            ui.add_sized(
                [220.0, 28.0],
                egui::TextEdit::singleline(&mut self.new_project_name)
                    .hint_text("New project name"),
            );
            if ui.button("Create project").clicked() {
                self.queue(
                    Section::Video,
                    "video_create",
                    ApiCall::VideoCreate(VideoProjectCreateRequest {
                        name: self.new_project_name.clone(),
                    }),
                );
            }
        });
        self.draw_result(ui, "video_projects");
        self.draw_result(ui, "video_create");
        let projects = project_rows(&self.video_projects);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Project").color(MUTED));
            egui::ComboBox::from_id_salt("video_project")
                .selected_text(
                    projects
                        .iter()
                        .find(|(id, _)| *id == self.selected_project_id)
                        .map(|(_, name)| name.clone())
                        .unwrap_or_else(|| "No project loaded".to_owned()),
                )
                .show_ui(ui, |ui| {
                    for (id, name) in &projects {
                        if ui
                            .selectable_label(
                                self.selected_project_id == *id,
                                format!("{name} · {id}"),
                            )
                            .clicked()
                        {
                            self.selected_project_id = id.clone();
                        }
                    }
                });
            ui.label(
                RichText::new(&self.selected_project_id)
                    .monospace()
                    .color(MUTED),
            );
        });
        ui.horizontal(|ui| {
            if ui.button("Choose video…").clicked() {
                self.video_file = rfd::FileDialog::new()
                    .add_filter("Video files", &["mp4", "mov", "mkv", "webm", "avi", "m4v"])
                    .pick_file();
            }
            let selected_name = self.video_file.as_ref()
                .and_then(|path| path.file_name())
                .and_then(|name| name.to_str())
                .unwrap_or("No video selected");
            ui.label(RichText::new(selected_name).color(MUTED));
            if self.video_file.is_some() && ui.small_button("Clear").clicked() {
                self.video_file = None;
            }
            let selected_file = self.video_file.clone();
            if ui.add_enabled(selected_file.is_some() && !self.selected_project_id.is_empty(), egui::Button::new("Upload & attach clip")).clicked() {
                if let Some(file) = selected_file {
                    self.queue(Section::Video, "video_upload", ApiCall::VideoUpload { file });
                }
            }
        });
        self.draw_result(ui, "video_upload");
        self.draw_result(ui, "video_clip_attach");
        ui.add_space(10.0);
        self.draw_timeline(ui);
        ui.add_space(12.0);
        ui.separator();
        ui.label(RichText::new("Clip operations").strong());
        ui.horizontal(|ui| {
            ui.label("Clip ID");
            ui.add_sized([180.0, 26.0], egui::TextEdit::singleline(&mut self.clip_id));
            ui.label("Timeline zoom");
            ui.add(egui::Slider::new(&mut self.timeline_zoom, 0.5..=3.0).step_by(0.1));
            if ui.button("Set zoom").clicked() {
                self.queue(
                    Section::Video,
                    "video_edit",
                    ApiCall::VideoEdit {
                        project_id: self.selected_project_id.clone(),
                        edit: VideoEdit::Zoom {
                            scale: self.timeline_zoom,
                        },
                    },
                );
            }
        });
        ui.horizontal(|ui| {
            ui.label("Trim in ms");
            ui.add(egui::DragValue::new(&mut self.trim_start_ms).speed(100.0));
            ui.label("Trim out ms");
            ui.add(egui::DragValue::new(&mut self.trim_end_ms).speed(100.0));
            if ui.button("Trim clip").clicked() {
                self.queue(
                    Section::Video,
                    "video_edit",
                    ApiCall::VideoEdit {
                        project_id: self.selected_project_id.clone(),
                        edit: VideoEdit::Trim {
                            clip_id: self.clip_id.clone(),
                            start_ms: self.trim_start_ms,
                            end_ms: self.trim_end_ms,
                        },
                    },
                );
            }
            ui.label("Split at ms");
            ui.add(egui::DragValue::new(&mut self.split_at_ms).speed(100.0));
            if ui.button("Split").clicked() {
                self.queue(
                    Section::Video,
                    "video_edit",
                    ApiCall::VideoEdit {
                        project_id: self.selected_project_id.clone(),
                        edit: VideoEdit::Split {
                            clip_id: self.clip_id.clone(),
                            at_ms: self.split_at_ms,
                        },
                    },
                );
            }
        });
        ui.horizontal(|ui| {
            ui.label("Move to index");
            ui.add(egui::DragValue::new(&mut self.reorder_index).range(0..=10000));
            if ui.button("Reorder").clicked() {
                self.queue(
                    Section::Video,
                    "video_edit",
                    ApiCall::VideoEdit {
                        project_id: self.selected_project_id.clone(),
                        edit: VideoEdit::Reorder {
                            clip_id: self.clip_id.clone(),
                            to_index: self.reorder_index,
                        },
                    },
                );
            }
            if ui.button("Delete clip").clicked() {
                self.queue(
                    Section::Video,
                    "video_edit",
                    ApiCall::VideoEdit {
                        project_id: self.selected_project_id.clone(),
                        edit: VideoEdit::Delete {
                            clip_id: self.clip_id.clone(),
                        },
                    },
                );
            }
            ui.separator();
            egui::ComboBox::from_id_salt("video_export_format")
                .selected_text(self.export_format.clone())
                .show_ui(ui, |ui| {
                    for format in ["mp4", "webm"] {
                        if ui
                            .selectable_label(self.export_format == format, format)
                            .clicked()
                        {
                            self.export_format = format.to_owned();
                        }
                    }
                });
            if ui.button("Export").clicked() {
                self.queue(
                    Section::Video,
                    "video_export",
                    ApiCall::VideoExport {
                        project_id: self.selected_project_id.clone(),
                        format: self.export_format.clone(),
                    },
                );
            }
        });
        self.draw_result(ui, "video_edit");
        self.draw_result(ui, "video_export");
        self.draw_generated_assets(ui);
        ui.label(RichText::new("Imports use a Core-managed media reference. Export jobs are polled and their finished file can be saved locally.").small().color(MUTED));
    }

    fn draw_timeline(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("TIMELINE").strong().color(MUTED));
            ui.label(
                RichText::new(format!("zoom {:.1}x", self.timeline_zoom))
                    .small()
                    .color(MUTED),
            );
        });
        let clips = selected_project_clips(&self.video_projects, &self.selected_project_id);
        if clips.is_empty() {
            ui.label(RichText::new("No clip timeline returned by Core.").color(WARN));
            return;
        }
        egui::ScrollArea::horizontal()
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for clip in clips {
                        let duration = clip.end_ms.saturating_sub(clip.start_ms).max(1000) as f32;
                        let width =
                            (duration / 1000.0 * 44.0 * self.timeline_zoom).clamp(126.0, 520.0);
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::new(width, 62.0), egui::Sense::click());
                        ui.painter().rect_filled(rect, 4.0, PANEL_ALT);
                        ui.painter().rect_stroke(
                            rect,
                            4.0,
                            Stroke::new(1.0, ACCENT),
                            egui::StrokeKind::Inside,
                        );
                        ui.painter().text(
                            rect.left_top() + Vec2::new(9.0, 9.0),
                            egui::Align2::LEFT_TOP,
                            clip.name,
                            egui::FontId::proportional(13.0),
                            TEXT,
                        );
                        ui.painter().text(
                            rect.left_bottom() + Vec2::new(9.0, -8.0),
                            egui::Align2::LEFT_BOTTOM,
                            format!("{}–{} ms", clip.start_ms, clip.end_ms),
                            egui::FontId::monospace(11.0),
                            MUTED,
                        );
                    }
                });
            });
    }

    fn draw_dsh_pairing(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Copy for DSH").on_hover_text("Copy the Core API pairing token").clicked() {
                let mut pairing_token = windows_studio_token("core-api-token")
                    .map(|mut token| std::mem::take(&mut *token))
                    .unwrap_or_default();
                self.pairing_feedback = Some(match take_core_api_pairing_token(&mut pairing_token) {
                    Some(token) => {
                        ui.ctx().copy_text(token.to_string());
                        "Copied. Paste into DSH Host Credentials, then clear the clipboard."
                    }
                    None => "Start Studio Core under this Windows account first.",
                });
            }
            if let Some(feedback) = self.pairing_feedback {
                ui.label(feedback);
            }
        });
        ui.add_space(8.0);
        ui.separator();
    }

    fn draw_profiles(&mut self, ui: &mut egui::Ui) {
        self.draw_dsh_pairing(ui);
        ui.horizontal(|ui| {
            if ui.button("Load profiles").clicked() {
                self.queue(Section::Profiles, "profiles", ApiCall::Profiles);
            }
            if ui.button("New profile").clicked() {
                self.profile_draft = Profile {
                    id: "new-profile".to_owned(),
                    label: String::new(),
                    ..Profile::default()
                };
                self.selected_profile_id = self.profile_draft.id.clone();
                self.provider_credential.zeroize();
                self.model_sizes.clear();
                self.model_qualities.clear();
                self.model_formats.clear();
                self.model_size_tables.clear();
                self.model_extra_bodies.clear();
                self.invalid_model_json.clear();
            }
            ui.label(
                RichText::new("Core API credentials stay in the desktop HTTP runtime; provider keys are stored by Core.")
                    .color(MUTED),
            );
        });
        ui.add_space(10.0);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_min_width(245.0);
                ui.label(RichText::new("SAVED PROFILES").strong().color(MUTED));
                ui.separator();
                for profile in &self.profiles {
                    let label = if profile.label.is_empty() {
                        profile.id.clone()
                    } else {
                        format!("{}\n{}", profile.label, profile.id)
                    };
                    if ui
                        .selectable_label(self.selected_profile_id == profile.id, label)
                        .clicked()
                    {
                        self.selected_profile_id = profile.id.clone();
                        self.profile_draft = profile.clone();
                        self.provider_credential.zeroize();
                        self.image_model = profile.model.clone();
                        self.model_sizes.clear();
                        self.model_qualities.clear();
                        self.model_formats.clear();
                        self.model_size_tables.clear();
                        self.model_extra_bodies.clear();
                        self.invalid_model_json.clear();
                    }
                }
                self.draw_result(ui, "profiles");
                self.draw_result(ui, "profile_save");
            });
            ui.separator();
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("PROFILE METADATA").strong().color(MUTED));
                ui.horizontal(|ui| {
                    ui.label("ID");
                    ui.add_sized(
                        [260.0, 26.0],
                        egui::TextEdit::singleline(&mut self.profile_draft.id),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("Name");
                    ui.add_sized(
                        [340.0, 26.0],
                        egui::TextEdit::singleline(&mut self.profile_draft.label),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("Provider");
                    ui.add_sized(
                        [340.0, 26.0],
                        egui::TextEdit::singleline(&mut self.profile_draft.provider)
                            .hint_text("OpenAI-compatible"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("Endpoint");
                    ui.add_sized(
                        [480.0, 26.0],
                        egui::TextEdit::singleline(&mut self.profile_draft.base_url)
                            .hint_text("https://api.example/v1"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("Image model");
                    ui.add_sized(
                        [280.0, 26.0],
                        egui::TextEdit::singleline(&mut self.profile_draft.model),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("Text model");
                    ui.add_sized(
                        [280.0, 26.0],
                        egui::TextEdit::singleline(
                            self.profile_draft.text_model.get_or_insert_with(String::new),
                        ),
                    );
                });
                if self.profile_draft.text_model.as_deref() == Some("") {
                    self.profile_draft.text_model = None;
                }
                let configured = self
                    .profile_draft
                    .credential_configured
                    .map(|v| {
                        if v {
                            "Configured in Core"
                        } else {
                            "Not configured in Core"
                        }
                    })
                    .unwrap_or("Unknown");
                ui.horizontal(|ui| {
                    ui.label("Provider key");
                    ui.add_sized(
                        [320.0, 26.0],
                        egui::TextEdit::singleline(&mut self.provider_credential)
                            .password(true)
                            .hint_text("enter new key; never returned by Core"),
                    );
                    if ui.button("Store key").clicked() {
                        let id = self.profile_draft.id.trim().to_owned();
                        let credential = Zeroizing::new(std::mem::take(&mut self.provider_credential));
                        if !id.is_empty() && !credential.trim().is_empty() {
                            self.queue(Section::Profiles, "provider_credential_save", ApiCall::SaveProfileCredential { id, credential });
                        }
                    }
                    if ui.add_enabled(self.profile_draft.credential_configured == Some(true), egui::Button::new("Clear key")).clicked() {
                        let id = self.profile_draft.id.trim().to_owned();
                        if !id.is_empty() {
                            self.queue(Section::Profiles, "provider_credential_clear", ApiCall::ClearProfileCredential { id });
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new(configured).color(
                        if self.profile_draft.credential_configured == Some(true) { OK } else { WARN },
                    ));
                });
                self.draw_result(ui, "provider_credential_save");
                self.draw_result(ui, "provider_credential_clear");
                ui.add_space(12.0);
                ui.label(
                    RichText::new("PER-MODEL CAPABILITY TABLE")
                        .strong()
                        .color(MUTED),
                );
                let keys: Vec<String> = self.profile_draft.models.keys().cloned().collect();
                let mut remove = Vec::new();
                for model in keys {
                    if let Some(cap) = self.profile_draft.models.get_mut(&model) {
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                [190.0, 24.0],
                                egui::Label::new(RichText::new(&model).monospace()).truncate(),
                            );
                            let sizes = self
                                .model_sizes
                                .entry(model.clone())
                                .or_insert_with(|| cap.sizes.join(", "));
                            ui.add_sized(
                                [220.0, 24.0],
                                egui::TextEdit::singleline(sizes)
                                    .hint_text("sizes, comma-separated"),
                            );
                            cap.sizes = split_list(sizes);
                            let qualities = self
                                .model_qualities
                                .entry(model.clone())
                                .or_insert_with(|| cap.qualities.join(", "));
                            ui.add_sized(
                                [150.0, 24.0],
                                egui::TextEdit::singleline(qualities).hint_text("qualities"),
                            );
                            cap.qualities = split_list(qualities);
                            let formats = self
                                .model_formats
                                .entry(model.clone())
                                .or_insert_with(|| cap.output_formats.join(", "));
                            ui.add_sized(
                                [140.0, 24.0],
                                egui::TextEdit::singleline(formats).hint_text("formats"),
                            );
                            cap.output_formats = split_list(formats);
                            ui.checkbox(&mut cap.supports_custom_size, "Custom size");
                            ui.checkbox(&mut cap.gif_support, "GIF");
                            ui.checkbox(&mut cap.edit_support, "Edit");
                            if ui.small_button("Remove").clicked() {
                                remove.push(model.clone());
                            }
                        });
                        ui.collapsing(format!("{model} JSON capabilities"), |ui| {
                            ui.label(RichText::new("sizeTable · aspect ratio → tier → literal size").color(MUTED));
                            let size_key = format!("{model}:sizeTable");
                            let size_json = self.model_size_tables.entry(model.clone()).or_insert_with(|| {
                                serde_json::to_string_pretty(&cap.size_table).unwrap_or_else(|_| "{}".to_owned())
                            });
                            ui.add(
                                egui::TextEdit::multiline(size_json)
                                    .font(egui::TextStyle::Monospace)
                                    .desired_rows(4)
                                    .hint_text("{\"1:1\":{\"standard\":\"1024x1024\"}}"),
                            );
                            match serde_json::from_str::<std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>>(size_json) {
                                Ok(table) => {
                                    cap.size_table = table;
                                    self.invalid_model_json.remove(&size_key);
                                }
                                Err(_) => {
                                    self.invalid_model_json.insert(size_key);
                                    ui.colored_label(ERR, "Invalid sizeTable JSON");
                                }
                            }
                            ui.label(RichText::new("extraBody · JSON passed through for Core validation").color(MUTED));
                            let extra_key = format!("{model}:extraBody");
                            let extra_json = self.model_extra_bodies.entry(model.clone()).or_insert_with(|| {
                                cap.extra_body.as_ref().map(|value| serde_json::to_string_pretty(value).unwrap_or_default()).unwrap_or_default()
                            });
                            ui.add(
                                egui::TextEdit::multiline(extra_json)
                                    .font(egui::TextStyle::Monospace)
                                    .desired_rows(4)
                                    .hint_text("optional JSON object"),
                            );
                            if extra_json.trim().is_empty() {
                                cap.extra_body = None;
                                self.invalid_model_json.remove(&extra_key);
                            } else {
                                match serde_json::from_str::<Value>(extra_json) {
                                    Ok(value) => {
                                        cap.extra_body = Some(value);
                                        self.invalid_model_json.remove(&extra_key);
                                    }
                                    Err(_) => {
                                        self.invalid_model_json.insert(extra_key);
                                        ui.colored_label(ERR, "Invalid extraBody JSON");
                                    }
                                }
                            }
                        });
                    }
                }
                for model in remove {
                    self.profile_draft.models.remove(&model);
                    self.model_sizes.remove(&model);
                    self.model_qualities.remove(&model);
                    self.model_formats.remove(&model);
                    self.model_size_tables.remove(&model);
                    self.model_extra_bodies.remove(&model);
                    self.invalid_model_json.retain(|key| !key.starts_with(&format!("{model}:")));
                }
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [250.0, 26.0],
                        egui::TextEdit::singleline(&mut self.new_model_id).hint_text("model name"),
                    );
                    if ui.button("Add model row").clicked() && !self.new_model_id.trim().is_empty()
                    {
                        self.profile_draft
                            .models
                            .entry(self.new_model_id.trim().to_owned())
                            .or_default();
                        self.new_model_id.clear();
                    }
                });
                ui.add_space(10.0);
                if !self.invalid_model_json.is_empty() {
                    ui.colored_label(ERR, "Fix invalid sizeTable or extraBody JSON before saving.");
                }
                if ui
                    .add_enabled(self.invalid_model_json.is_empty(), egui::Button::new("Save profile metadata"))
                    .clicked() {
                    let id = self.profile_draft.id.trim().to_owned();
                    if !id.is_empty() {
                        let update = ProfileUpdate {
                            label: self.profile_draft.label.clone(),
                            provider: self.profile_draft.provider.clone(),
                            base_url: self.profile_draft.base_url.clone(),
                            model: self.profile_draft.model.clone(),
                            text_model: self.profile_draft.text_model.clone(),
                            models: self.profile_draft.models.clone(),
                        };
                        self.queue(
                            Section::Profiles,
                            "profile_save",
                            ApiCall::SaveProfile {
                                id,
                                profile: update,
                            },
                        );
                    }
                }
            });
        });
        ui.add_space(8.0);
        ui.label(RichText::new("PUT /api/v1/profiles/{id} saves metadata; provider keys use Core's credential endpoint and are never echoed.").small().color(MUTED));
    }

    fn draw_generated_assets(&mut self, ui: &mut egui::Ui) {
        let failed_downloads: Vec<_> = self
            .results
            .iter()
            .filter(|(label, result)| label.starts_with("asset_download:") && result.tone == ERR)
            .map(|(label, result)| (label.clone(), result.status.clone()))
            .collect();
        if self.generated_assets.is_empty() && failed_downloads.is_empty() {
            return;
        }
        ui.add_space(14.0);
        ui.separator();
        ui.label(RichText::new("COMPLETED ASSETS").strong().color(MUTED));
        let mut save_feedback = None;
        for asset in &self.generated_assets {
            egui::Frame::group(ui.style())
                .fill(PANEL)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&asset.file_name).strong());
                        ui.label(RichText::new(format!("{} · {} bytes", asset.media_type, asset.byte_len)).small().color(MUTED));
                    });
                    ui.label(RichText::new(format!("Job {} · asset {}", asset.job_id, asset.asset_id)).small().monospace().color(MUTED));
                    if let Some(texture) = &asset.texture {
                        ui.add(
                            egui::Image::new((texture.id(), texture.size_vec2()))
                                .max_size(Vec2::new(520.0, 420.0)),
                        );
                        if asset.is_gif {
                            ui.label(RichText::new("GIF animation is saved intact; preview shows only its first frame.").small().color(WARN));
                        } else if asset.media_type == "image/gif" {
                            ui.label(RichText::new("Content-Type says GIF, but the downloaded bytes did not pass GIF signature validation.").small().color(ERR));
                        }
                    } else {
                        ui.label(RichText::new("Preview unavailable; the downloaded original can still be saved.").color(WARN));
                    }
                    if ui.button("Save as…").clicked() {
                        if let Some(destination) = rfd::FileDialog::new()
                            .set_file_name(&asset.file_name)
                            .save_file()
                        {
                            save_feedback = Some(match std::fs::copy(&asset.temp_path, &destination) {
                                Ok(_) => format!("Saved {}", destination.display()),
                                Err(_) => "Could not save the downloaded asset.".to_owned(),
                            });
                        }
                    }
                });
        }
        for (label, status) in failed_downloads {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{label}: {status}")).color(ERR));
                if let Some(ids) = label.strip_prefix("asset_download:") {
                    let mut parts = ids.splitn(2, ':');
                    if let (Some(job_id), Some(asset_id)) = (parts.next(), parts.next()) {
                        let key = format!("{job_id}:{asset_id}");
                        if ui
                            .add_enabled(!self.requested_assets.contains(&key), egui::Button::new("Retry"))
                            .clicked()
                        {
                            self.requested_assets.insert(key);
                            self.queue(
                                Section::CloudImage,
                                &label,
                                ApiCall::DownloadAsset {
                                    job_id: job_id.to_owned(),
                                    asset_id: asset_id.to_owned(),
                                },
                            );
                        }
                    }
                }
            });
        }
        if let Some(status) = save_feedback {
            self.save_status = status;
        }
        if !self.save_status.is_empty() {
            ui.label(RichText::new(&self.save_status).small().color(OK));
        }
    }

    fn draw_result(&self, ui: &mut egui::Ui, key: &str) {
        if let Some(result) = self.results.get(key) {
            ui.add_space(5.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(key.replace('_', " ").to_uppercase())
                        .small()
                        .strong()
                        .color(MUTED),
                );
                ui.label(RichText::new(&result.status).color(result.tone));
            });
            if let Some(body) = &result.body {
                egui::CollapsingHeader::new("Core response")
                    .id_salt(format!("response_{key}"))
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut redacted_json(body))
                                .font(egui::TextStyle::Monospace)
                                .desired_rows(5)
                                .interactive(false),
                        );
                    });
            }
        }
    }
}

impl eframe::App for StudioApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_results(ctx);
        self.draw_top_bar(ctx);
        self.draw_navigation(ctx);
        self.draw_content(ctx);
        ctx.request_repaint_after(std::time::Duration::from_millis(80));
    }
}

impl Drop for StudioApp {
    fn drop(&mut self) {
        self.pairing_token.zeroize();
        self.provider_credential.zeroize();
        for asset in &self.generated_assets {
            let _ = std::fs::remove_file(&asset.temp_path);
        }
    }
}

fn take_core_api_pairing_token(input: &mut String) -> Option<Zeroizing<String>> {
    let token = {
        let candidate = input.trim();
        candidate
            .strip_prefix(CORE_API_TOKEN_PREFIX)
            .filter(|suffix| {
                suffix.len() == CORE_API_TOKEN_SUFFIX_LEN
                    && suffix.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
            .map(|_| Zeroizing::new(candidate.to_owned()))
    };
    input.zeroize();
    token
}

fn valid_comfy_prompt_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn is_terminal_job_state(state: &str) -> bool {
    matches!(state.to_ascii_lowercase().as_str(), "succeeded" | "failed" | "cancelled")
}

fn is_gpt_image_2(profile: &Profile, model: &str) -> bool {
    let provider = profile.provider.to_ascii_lowercase();
    let model = model.to_ascii_lowercase();
    provider.contains("openai") && (model == "gpt-image-2" || model.starts_with("gpt-image-2."))
}

fn effective_size_table(
    profile: &Profile,
    model: &str,
    caps: &api::ModelCapabilities,
) -> std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> {
    if !caps.size_table.is_empty() {
        return caps.size_table.clone();
    }
    if !is_gpt_image_2(profile, model) {
        return Default::default();
    }
    [
        ("1:1", "1024x1024"),
        ("3:2", "1536x1024"),
        ("2:3", "1024x1536"),
    ]
    .into_iter()
    .map(|(ratio, size)| {
        (
            ratio.to_owned(),
            [("standard".to_owned(), size.to_owned())].into_iter().collect(),
        )
    })
    .collect()
}

fn provider_default_quality(profile: &Profile, model: &str) -> Option<String> {
    is_gpt_image_2(profile, model).then(|| "auto".to_owned())
}

fn provider_default_format(profile: &Profile, model: &str) -> Option<String> {
    is_gpt_image_2(profile, model).then(|| "png".to_owned())
}

fn apply_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(10.0, 6.0);
    style.visuals.dark_mode = true;
    style.visuals.panel_fill = BG;
    style.visuals.window_fill = PANEL;
    style.visuals.extreme_bg_color = Color32::from_rgb(16, 19, 17);
    style.visuals.faint_bg_color = PANEL;
    style.visuals.widgets.noninteractive.bg_fill = PANEL;
    style.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    style.visuals.widgets.inactive.bg_fill = PANEL_ALT;
    style.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(52, 62, 52);
    style.visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, TEXT);
    style.visuals.widgets.active.bg_fill = Color32::from_rgb(65, 78, 59);
    style.visuals.widgets.active.fg_stroke = Stroke::new(1.0, TEXT);
    style.visuals.selection.bg_fill = Color32::from_rgb(72, 102, 60);
    style.visuals.selection.stroke = Stroke::new(1.0, TEXT);
    style.visuals.window_stroke = Stroke::new(1.0, Color32::from_rgb(56, 64, 57));
    ctx.set_style(style);
}

fn response_status(reply: &ApiReply) -> (Color32, String) {
    let body = &reply.body;
    let code = body.pointer("/error/code").and_then(Value::as_str);
    let message = body.pointer("/error/message").and_then(Value::as_str);
    if reply.http_status >= 400 || code.is_some() {
        return (
            ERR,
            format!(
                "HTTP {} · {}: {}",
                reply.http_status,
                code.unwrap_or("core_error"),
                message.unwrap_or("Request rejected.")
            ),
        );
    }
    let status = body
        .pointer("/data/state")
        .or_else(|| body.pointer("/data/status"))
        .or_else(|| body.get("status"))
        .and_then(Value::as_str);
    match status {
        Some("accepted" | "queued" | "running") => (
            WARN,
            format!("HTTP {} · job {}", reply.http_status, status.unwrap_or("accepted")),
        ),
        Some("succeeded") => (OK, format!("HTTP {} · succeeded", reply.http_status)),
        Some("failed" | "cancelled") => (
            ERR,
            format!(
                "HTTP {} · {}",
                reply.http_status,
                status.unwrap_or("failed")
            ),
        ),
        Some(other) => (
            MUTED,
            format!("HTTP {} · Core status: {other}", reply.http_status),
        ),
        None => (
            WARN,
            format!(
                "HTTP {} · response received; completion state unknown",
                reply.http_status
            ),
        ),
    }
}

fn decode_profiles(body: &Value) -> Option<Vec<Profile>> {
    let data = body.get("data").unwrap_or(body);
    let rows = data
        .as_array()
        .or_else(|| data.get("profiles").and_then(Value::as_array))?;
    serde_json::from_value(Value::Array(rows.clone())).ok()
}

fn project_rows(body: &Value) -> Vec<(String, String)> {
    let data = body.get("data").unwrap_or(body);
    let Some(rows) = data
        .as_array()
        .or_else(|| data.get("projects").and_then(Value::as_array))
    else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let id = row
                .get("id")
                .or_else(|| row.get("projectId"))?
                .as_str()?
                .to_owned();
            let name = row
                .get("name")
                .or_else(|| row.get("label"))
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned();
            Some((id, name))
        })
        .collect()
}

#[derive(Clone)]
struct TimelineClip {
    name: String,
    start_ms: u64,
    end_ms: u64,
}

fn selected_project_clips(body: &Value, selected: &str) -> Vec<TimelineClip> {
    let data = body.get("data").unwrap_or(body);
    let rows = data
        .as_array()
        .or_else(|| data.get("projects").and_then(Value::as_array));
    let Some(project) = rows.and_then(|items| {
        items.iter().find(|item| {
            item.get("id")
                .or_else(|| item.get("projectId"))
                .and_then(Value::as_str)
                == Some(selected)
        })
    }) else {
        return Vec::new();
    };
    let Some(clips) = project.get("clips").and_then(Value::as_array) else {
        return Vec::new();
    };
    clips
        .iter()
        .enumerate()
        .map(|(index, clip)| {
            let start = clip
                .get("startMs")
                .or_else(|| clip.get("inMs"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let end = clip
                .get("endMs")
                .or_else(|| clip.get("outMs"))
                .and_then(Value::as_u64)
                .or_else(|| {
                    clip.get("durationMs")
                        .and_then(Value::as_u64)
                        .map(|d| start.saturating_add(d))
                })
                .unwrap_or(start.saturating_add(1000));
            TimelineClip {
                name: clip
                    .get("name")
                    .or_else(|| clip.get("id"))
                    .or_else(|| clip.get("clipId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Clip {}", index + 1)),
                start_ms: start,
                end_ms: end,
            }
        })
        .collect()
}

fn nonempty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn redacted_json(value: &Value) -> String {
    fn redact(value: &Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| {
                        let normalized: String = key
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric())
                            .flat_map(char::to_lowercase)
                            .collect();
                        let sensitive = normalized == "token"
                            || normalized.ends_with("token")
                            || normalized.contains("apikey")
                            || normalized == "authorization"
                            || normalized == "password"
                            || normalized.ends_with("password")
                            || normalized == "cookie"
                            || normalized.ends_with("cookie")
                            || normalized.contains("privatekey")
                            || normalized == "secret"
                            || normalized.ends_with("secret")
                            || normalized == "credentialvalue"
                            || normalized == "providerkey";
                        (
                            key.clone(),
                            if sensitive {
                                Value::String("[redacted]".to_owned())
                            } else {
                                redact(value)
                            },
                        )
                    })
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(redact).collect()),
            _ => value.clone(),
        }
    }
    serde_json::to_string_pretty(&redact(value)).unwrap_or_else(|_| "{}".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_handoff_only_accepts_generated_api_tokens_and_clears_input() {
        let expected = "studio_0123456789abcdef0123456789abcdef";
        let mut api_token = expected.to_owned();
        let copied = take_core_api_pairing_token(&mut api_token).unwrap();
        assert_eq!(copied.as_str(), expected);
        assert!(api_token.is_empty());

        for mut rejected in [
            "studio-admin_0123456789abcdef0123456789abcdef".to_owned(),
            "provider-secret".to_owned(),
            "studio_0123456789abcdef".to_owned(),
        ] {
            assert!(take_core_api_pairing_token(&mut rejected).is_none());
            assert!(rejected.is_empty());
        }
    }

    #[test]
    fn terminal_states_stop_automatic_job_polling() {
        assert!(!is_terminal_job_state("queued"));
        assert!(!is_terminal_job_state("running"));
        assert!(is_terminal_job_state("succeeded"));
        assert!(is_terminal_job_state("failed"));
        assert!(is_terminal_job_state("cancelled"));
    }

    #[test]
    fn gpt_image_two_defaults_resolve_ratio_to_literal_pixels() {
        let profile = Profile {
            provider: "openai-compatible".into(),
            ..Profile::default()
        };
        let table = effective_size_table(&profile, "gpt-image-2.1", &api::ModelCapabilities::default());
        assert_eq!(table["1:1"]["standard"], "1024x1024");
        assert_eq!(table["3:2"]["standard"], "1536x1024");
        assert_eq!(provider_default_quality(&profile, "gpt-image-2.1").as_deref(), Some("auto"));
        assert_eq!(provider_default_format(&profile, "gpt-image-2.1").as_deref(), Some("png"));
    }

    #[test]
    fn response_status_renders_receipt_state_from_data() {
        let reply = ApiReply {
            http_status: 202,
            body: serde_json::json!({"status":"succeeded","data":{"jobId":"job-1","state":"running","artifacts":[]}}),
            downloaded_asset: None,
        };
        let (tone, status) = response_status(&reply);
        assert_eq!(tone, WARN);
        assert!(status.contains("running"));
    }
}
