use std::path::PathBuf;
use std::sync::Arc;

use qf_client::command::ClientCommand;
use qf_client::ui::{Menu, MenuItem};
use qf_content::assets::AssetManager;
use qf_render::canvas::{Canvas, Screen};
use qf_render::context::GpuContext;
use qf_render::overlay::OverlayRenderer;

fn test_font() -> Option<Vec<u8>> {
    let base = std::env::var_os("WARSOW_BASEWSW")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)\Warsow 2.1\basewsw"));
    if let Ok(Some(font)) = qf_content::bsp::find_pk3_entry(
        &base.join("data0_21.pk3"),
        "fonts/DroidSans.ttf",
        16 * 1024 * 1024,
    ) {
        return Some(font);
    }
    let mut candidates = Vec::new();
    if let Some(windows) = std::env::var_os("WINDIR") {
        candidates.push(PathBuf::from(windows).join("Fonts").join("segoeui.ttf"));
    }
    candidates.push(PathBuf::from(
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ));
    candidates
        .into_iter()
        .find_map(|path| std::fs::read(path).ok())
}

fn render_menu(context: &mut GpuContext, font: &[u8], width: u32, height: u32) -> Vec<u8> {
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let texture = context.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("UI test target"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let row_bytes = width * 4;
    let padded = row_bytes.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = context.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("UI test readback"),
        size: u64::from(padded * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut overlay = OverlayRenderer::new(
        &context.device,
        &context.queue,
        format,
        Arc::new(AssetManager::new()),
    );
    overlay.hud.set_ui_font(font.to_vec(), None).unwrap();
    overlay.resize(&context.device, width, height);
    let mut menu = Menu::new(
        "LOCAL GAME",
        vec![
            MenuItem {
                label: "SELECT MAP".into(),
                action: ClientCommand::ResumeGame,
            },
            MenuItem {
                label: "BACK".into(),
                action: ClientCommand::ResumeGame,
            },
        ],
    );
    menu.open();
    menu.set_dim_background(false);
    let mut canvas = Canvas::default();
    canvas.draw_solid_rect(
        0.0,
        0.0,
        width as f32,
        height as f32,
        [17.0 / 255.0, 21.0 / 255.0, 28.0 / 255.0, 1.0],
    );
    menu.draw(
        &Screen {
            width: width as f32,
            height: height as f32,
            scale: 1.0,
        },
        None,
        &mut canvas,
    );
    let mut encoder = context.device.create_command_encoder(&Default::default());
    {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("UI test clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    overlay.render_offscreen(
        &context.device,
        &context.queue,
        format,
        &mut context.uploads,
        &mut encoder,
        &view,
        &canvas,
        [width as f32, height as f32],
        0.0,
    );
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(height),
            },
        },
        extent,
    );
    context.uploads.finish_and_recall_on_submit(&encoder);
    context.queue.submit([encoder.finish()]);
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |result| {
        result.expect("map UI test buffer")
    });
    context
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let mapped = slice.get_mapped_range().unwrap();
    let pixels = mapped
        .chunks(padded as usize)
        .take(height as usize)
        .flat_map(|row| row[..row_bytes as usize].iter().copied())
        .collect();
    drop(mapped);
    readback.unmap();
    pixels
}

#[test]
fn styled_menu_renders_text_at_standard_and_small_sizes() {
    let Some(font) = test_font() else {
        eprintln!("SKIPPED: UI render test requires an installed game or system font");
        return;
    };
    let mut context = match GpuContext::new_headless() {
        Ok(context) => context,
        Err(error) => {
            eprintln!("SKIPPED: UI render test requires a GPU adapter: {error}");
            return;
        }
    };
    for (width, height) in [(1280, 720), (320, 180)] {
        let pixels = render_menu(&mut context, &font, width, height);
        let bright = pixels
            .chunks_exact(4)
            .filter(|pixel| pixel[0] > 180 && pixel[1] > 180 && pixel[2] > 180)
            .count();
        assert!(
            bright > 40,
            "styled text did not render at {width}x{height}"
        );
        if width == 1280
            && let Some(path) = std::env::var_os("QF_UI_CAPTURE")
        {
            image::save_buffer(path, &pixels, width, height, image::ColorType::Rgba8).unwrap();
        }
    }
}
