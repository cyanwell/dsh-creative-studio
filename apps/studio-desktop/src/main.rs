#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent_drawer;
mod api;
mod app;
mod audio_engine;
mod brand;
mod canvas;
mod design_board;
mod gallery3d;
mod inpaint_mask;
mod midi_studio;
mod motion;
mod rig_studio;
mod storyboard_studio;
mod theme;
mod video_preview;
mod video_studio;
#[cfg(test)]
mod tests;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        multisampling: 4,
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("DSH 创作工作台")
            .with_inner_size([1480.0, 940.0])
            .with_min_inner_size([1080.0, 720.0])
            .with_visible(true)
            .with_active(true),
        ..Default::default()
    };
    eframe::run_native(
        "DSH 创作工作台",
        options,
        Box::new(|cc| {
            cc.egui_ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Visible(true));
            cc.egui_ctx.send_viewport_cmd(eframe::egui::ViewportCommand::Focus);
            Ok(Box::new(app::StudioApp::new(cc)))
        }),
    )
}
