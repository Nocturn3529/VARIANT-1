use eframe::egui::*;

#[derive(Clone, Copy, Debug, Hash)]
pub enum Icon {
    Clip,
    People,
    Chat,
    Display,
    Cloud,
    Plug,
    Key,
    Voice,
    Info,
    Sliders,
    Book,
    Bulb,
    #[cfg(target_os = "macos")]
    Image,
    Check,
    Sidebar,
    Detach,
    Folder,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    File,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    Changes,
    Terminal,
    Plus,
    Clock,
    Search,
    Gear,
    Model,
    ChevronDown,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    ChevronRight,
    Send,
    Dock,
    Pulse,
    Close,
    Globe,
    Refresh,
    More,
    #[cfg(any(target_os = "macos", windows))]
    Back,
    #[cfg(any(target_os = "macos", windows))]
    Forward,
    #[cfg(target_os = "macos")]
    Camera,
    #[cfg(target_os = "macos")]
    Copy,
    Windows,
    Layout,
    Resize,
    Grip,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    Collapse,
    Log,
    Gauge,
    Cache,
    Helix,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    List,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    Branch,
}

impl Icon {
    fn path(self) -> &'static str {
        match self {
            Self::Clip => "M20 11 11 20a5.5 5.5 0 0 1-8-8l9-9a4 4 0 0 1 6 6l-9 9a2 2 0 0 1-3-3l8-8",
            Self::People => {
                "M2 20v-2a5 5 0 0 1 5-5h3a5 5 0 0 1 5 5v2M5 7a3.5 3.5 0 1 1 7 0 3.5 3.5 0 1 1-7 0Zm10-3a3.5 3.5 0 0 1 0 7m2 2a5 5 0 0 1 5 5v2"
            }
            Self::Chat => "M14 14H8l-5 4V4h13v7M10 17h6l5 4V9h-2",
            Self::Display => "M3 4h18v13H3Zm6 17h6m-3 0v-4",
            Self::Cloud => "M6 18a4.5 4.5 0 1 1 0-9A6.5 6.5 0 0 1 19 11a3.5 3.5 0 0 1-1 7Z",
            Self::Plug => "M8 3v6m8-6v6M5 9h14v3a7 7 0 0 1-14 0Zm7 10v3",
            Self::Key => "M15 3a6 6 0 1 1-1 12l-3 3H8v3H3v-5l6-6a6 6 0 0 1 6-7ZM17 7l.01.01",
            Self::Voice => "M3 10v4m4-8v12m5-16v20m5-16v12m4-8v4",
            Self::Info => "M21 12a9 9 0 1 1-18 0 9 9 0 1 1 18 0ZM12 8v.2M11 12h1v5m-1 0h2",
            Self::Sliders => {
                "M3 7h10m4 0h4M3 17h4m4 0h10M13 7a2 2 0 1 0 4 0 2 2 0 1 0-4 0ZM7 17a2 2 0 1 0 4 0 2 2 0 1 0-4 0Z"
            }
            Self::Book => {
                "M3 5c3-1.5 6-1.5 9 0 3-1.5 6-1.5 9 0v15c-3-1.5-6-1.5-9 0-3-1.5-6-1.5-9 0ZM12 5v15"
            }
            Self::Bulb => "M9 17h6c0-3 4-4 4-9a7 7 0 0 0-14 0c0 5 4 6 4 9ZM10 21h4",
            #[cfg(target_os = "macos")]
            Self::Image => {
                "M3 4h18v16H3Zm0 12 5-5 5 5 3-3 5 5M15 9a1.5 1.5 0 1 0 3 0 1.5 1.5 0 0 0-3 0Z"
            }
            Self::Check => "M4 13l5 5L20 6",
            Self::Sidebar => "M3 4h18v16H3ZM8 4v16",
            Self::Detach => "M13 3h8v8M21 3 11 13M9 5H3v16h16v-6",
            Self::Folder => "M3 6h7l2 2h9v12H3Z",
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Self::File => "M14 3H5v18h14V8Zm0 0v5h5M8 12h8m-8 4h6",
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Self::Changes => "M14 3H6v18h12V7Zm0 0v4h4M12 9.5v5M9.5 12h5M9.5 17.5h5",
            Self::Terminal => "m4 6 6 6-6 6m9 0h7",
            Self::Plus => "M12 5v14M5 12h14",
            Self::Clock => "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0ZM12 6v6l4 2",
            Self::Search => "M10.5 17a6.5 6.5 0 1 0 0-13 6.5 6.5 0 0 0 0 13Zm5-1 4.5 4.5",
            Self::Gear => {
                "M9.98 5.4 10.19 2.67A9.5 9.5 0 0 1 13.81 2.67L14.02 5.4A6.9 6.9 0 0 1 16.71 6.95L19.17 5.77A9.5 9.5 0 0 1 20.98 8.91L18.72 10.45A6.9 6.9 0 0 1 18.72 13.55L20.98 15.09A9.5 9.5 0 0 1 19.17 18.23L16.71 17.05A6.9 6.9 0 0 1 14.02 18.6L13.81 21.33A9.5 9.5 0 0 1 10.19 21.33L9.98 18.6A6.9 6.9 0 0 1 7.29 17.05L4.83 18.23A9.5 9.5 0 0 1 3.02 15.09L5.28 13.55A6.9 6.9 0 0 1 5.28 10.45L3.02 8.91A9.5 9.5 0 0 1 4.83 5.77L7.29 6.95A6.9 6.9 0 0 1 9.98 5.4ZM14.6 12a2.6 2.6 0 1 1-5.2 0 2.6 2.6 0 1 1 5.2 0Z"
            }
            Self::Model => "m3 8 9-5 9 5-9 5-9-5Zm0 5 9 5 9-5",
            Self::ChevronDown => "m5 9 7 7 7-7",
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Self::ChevronRight => "m9 5 7 7-7 7",
            Self::Send => "M12 20V4m-6 6 6-6 6 6",
            Self::Dock => "M3 4h18v16H3Zm13 0v16",
            Self::Pulse => "M3 12h4l2.5-6 5 12L17 12h4",
            Self::Close => "m6 6 12 12M6 18 18 6",
            Self::Globe => {
                "M21 12a9 9 0 1 1-18 0 9 9 0 0 1 18 0ZM3 12h18M12 3c5 5 5 13 0 18-5-5-5-13 0-18Z"
            }
            Self::Refresh => "M20 10a8 8 0 1 0-2 8M20 3v7h-7",
            Self::More => {
                "M4.5 12a1 1 0 1 0 2 0 1 1 0 1 0-2 0Zm6.5 0a1 1 0 1 0 2 0 1 1 0 1 0-2 0Zm6.5 0a1 1 0 1 0 2 0 1 1 0 1 0-2 0Z"
            }
            #[cfg(any(target_os = "macos", windows))]
            Self::Back => "M20 12H4m6-6-6 6 6 6",
            #[cfg(any(target_os = "macos", windows))]
            Self::Forward => "M4 12h16m-6-6 6 6-6 6",
            #[cfg(target_os = "macos")]
            Self::Camera => "M3 4h18v16H3Zm0 12 5-5 5 5 3-3 5 5M15 8h.01",
            #[cfg(target_os = "macos")]
            Self::Copy => "M9 9h11v11H9ZM5 15H4V4h11v1",
            Self::Windows => "M4 8h12v12H4Zm4-4h12v12",
            Self::Layout => "M3 4h18v16H3Zm9 0v16M3 12h18",
            Self::Resize => "M4 10V4h6m4 0h6v6M4 14v6h6m4 0h6v-6",
            Self::Grip => "M9 6h.01M15 6h.01M9 12h.01M15 12h.01M9 18h.01M15 18h.01",
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Self::Collapse => "M5 3v18m15-9H9m5-5-5 5 5 5",
            Self::Log => {
                "M5 4h14a3 3 0 0 1 3 3v10a3 3 0 0 1-3 3H5a3 3 0 0 1-3-3V7a3 3 0 0 1 3-3Zm2 5 3 3-3 3m6 0h4"
            }
            Self::Cache => {
                "M3.5 6c0-4.7 17-4.7 17 0s-17 4.7-17 0Zm0 0v12c0 4.7 17 4.7 17 0V6m-17 6c0 4.7 17 4.7 17 0"
            }
            Self::Helix => {
                "M5 2c0 10 14 10 14 20M19 2C19 12 5 12 5 22M5.5 5h13m-10 4h7m-7 6h7m-10 4h13"
            }
            Self::Gauge => {
                "M4.2 18a10 10 0 1 1 15.6 0H4.2ZM12 6V4m-7 7H2.5m19 0H19m-7 3 4-6m-3 6a1 1 0 1 1-2 0 1 1 0 1 1 2 0Z"
            }
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Self::List => "M4 6h2m3 0h11M4 12h2m3 0h11M4 18h2m3 0h11",
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Self::Branch => {
                "M6 8v8m0-14a3 3 0 1 0 0 6 3 3 0 1 0 0-6Zm0 14a3 3 0 1 0 0 6 3 3 0 1 0 0-6Zm12-14a3 3 0 1 0 0 6 3 3 0 1 0 0-6ZM6 16c0-6 12-2 12-8"
            }
        }
    }
}

fn texture(ctx: &Context, icon: Icon, size: u32) -> TextureHandle {
    let key = Id::unique(("deck icon", icon, size));
    if let Some(texture) = ctx.data(|data| data.get_temp::<TextureHandle>(key)) {
        return texture;
    }
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path fill="none" stroke="white" stroke-linecap="round" stroke-linejoin="round" stroke-width="1.5" d="{}"/></svg>"#,
        icon.path()
    );
    let tree = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default())
        .expect("bundled deck icon");
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size).unwrap();
    let scale = size as f32 / 24.;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let image = ColorImage::from_rgba_premultiplied([size as usize; 2], pixmap.data());
    let texture = ctx.load_texture("deck icon", image, TextureOptions::LINEAR);
    ctx.data_mut(|data| data.insert_temp(key, texture.clone()));
    texture
}

pub fn symbol(p: &Painter, center: Pos2, icon: Icon, color: Color32) {
    symbol_at(p, center, icon, color, 16.);
}

pub fn symbol_at(p: &Painter, center: Pos2, icon: Icon, color: Color32, points: f32) {
    let ppp = p.pixels_per_point();
    let size = (points * ppp).round().clamp(12., 96.) as u32;
    let length = size as f32 / ppp;
    let origin = pos2(
        ((center.x - length / 2.) * ppp).round() / ppp,
        ((center.y - length / 2.) * ppp).round() / ppp,
    );
    let area = Rect::from_min_size(origin, Vec2::splat(length));
    if p.clip_rect().intersects(area) {
        let handle = texture(p.ctx(), icon, size);
        p.image(
            handle.id(),
            area,
            Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
            color,
        );
    }
}
