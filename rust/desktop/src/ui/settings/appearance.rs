use super::*;
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Preferences {
    compact: bool,
    reduced_motion: bool,
    canvas: Canvas,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            compact: true,
            reduced_motion: false,
            canvas: Canvas::default(),
        }
    }
}

const FILE: &str = "desktop-appearance-v1.json";

fn path(root: &Path) -> io::Result<std::path::PathBuf> {
    if !root.is_absolute() || !root.symlink_metadata()?.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = root.join(FILE);
    match path.symlink_metadata() {
        Ok(meta) if !meta.is_file() || meta.len() > 1024 => Err(io::ErrorKind::InvalidData.into()),
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(path),
    }
}

impl Preferences {
    fn read(root: &Path) -> io::Result<Self> {
        use io::Read;
        match std::fs::File::open(path(root)?) {
            Ok(file) => Ok(serde_json::from_reader(file.take(1025))?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    fn write(self, root: &Path) -> io::Result<()> {
        let path = path(root)?;
        let temp = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer(temp.as_file(), &self)?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        Ok(())
    }
}

// egui shares context data and style across the main and detached viewports.
#[derive(Clone, Copy, Default)]
struct State {
    prefs: Preferences,
    system_reduced: bool,
    temporary: bool,
}

fn id() -> Id {
    Id::unique("native profile appearance")
}

fn state(ctx: &Context) -> State {
    ctx.data(|d| d.get_temp(id())).unwrap_or_default()
}

pub(in crate::ui) fn compact(ctx: &Context) -> bool {
    state(ctx).prefs.compact
}

pub(in crate::ui) fn reduced_motion(ctx: &Context) -> bool {
    let s = state(ctx);
    s.prefs.reduced_motion || s.system_reduced
}

fn apply(ctx: &Context, prefs: State) {
    ctx.data_mut(|d| d.insert_temp(id(), prefs));
    let compact = super::compact(ctx);
    let reduced = super::reduced_motion(ctx);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = if compact { vec2(6., 4.) } else { vec2(9., 7.) };
        s.spacing.button_padding = if compact { vec2(7., 3.) } else { vec2(9., 5.) };
        s.animation_time = if reduced {
            0.
        } else {
            Style::default().animation_time
        };
    });
    ctx.request_repaint();
}

#[cfg(target_os = "macos")]
fn system_reduced() -> bool {
    let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace();
    // NSWorkspace exposes this read-only accessibility setting since macOS 10.12.
    unsafe { objc2::msg_send![&*workspace, accessibilityDisplayShouldReduceMotion] }
}

#[cfg(not(target_os = "macos"))]
fn system_reduced() -> bool {
    false
}

impl Desktop {
    pub(in crate::ui) fn apply_appearance(&self, ctx: &Context) {
        let system_reduced = system_reduced();
        match ctx.data(|d| d.get_temp::<State>(id())) {
            Some(mut s) if s.system_reduced != system_reduced => {
                s.system_reduced = system_reduced;
                apply(ctx, s);
            }
            None => {
                let prefs = Preferences::read(&self.config.data).unwrap_or_default();
                apply(
                    ctx,
                    State {
                        prefs,
                        system_reduced,
                        ..Default::default()
                    },
                );
            }
            _ => (),
        }
    }
}

pub(in crate::ui) fn welcome_scene(
    ui: &Ui,
    rect: Rect,
    logo: &TextureHandle,
    writing: bool,
    session: &str,
) {
    let ctx = ui.ctx();
    welcome(
        ui,
        rect,
        logo,
        !reduced_motion(ctx),
        writing,
        state(ctx).prefs.canvas,
        session,
    );
}

const SCENES: [(Canvas, &str); 6] = [
    (Canvas::Ridgeline, "Ridgeline"),
    (Canvas::Meadow, "Meadow"),
    (Canvas::Fireflies, "Fireflies"),
    (Canvas::Cells, "Cells"),
    (Canvas::Mascot, "Mascot"),
    (Canvas::Logo, "Logo"),
];

fn scene_picker(ui: &mut Ui, logo: &TextureHandle, selected: &mut Canvas) {
    forms::section(ui, "New chat canvas");
    let gap = 8.;
    let across = if ui.available_width() < 572. { 3 } else { 6 };
    let width = ((ui.available_width() - gap * (across - 1) as f32) / across as f32).floor();
    for row in SCENES.chunks(across) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for &(scene, title) in row {
                let (rect, hit) = ui.allocate_exact_size(vec2(width, 90.), Sense::click());
                if hit.clicked() {
                    *selected = scene;
                }
                let active = *selected == scene;
                hit.widget_info(|| {
                    WidgetInfo::selected(Role::RadioButton, hit.enabled(), active, title)
                });
                let hover = hit.hovered() || hit.has_focus();
                hit.on_hover_cursor(CursorIcon::PointingHand);
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                let p = ui.painter();
                let (image, label) = rect.split_top_bottom_at_y(rect.bottom() - 28.);
                crate::art::canvas_sample(ui, image, logo, scene);
                p.rect_filled(
                    label,
                    0.,
                    if hover || active {
                        RAISED
                    } else {
                        Color32::from_gray(25)
                    },
                );
                p.text(
                    label.center(),
                    Align2::CENTER_CENTER,
                    title,
                    FontId::monospace(11.5),
                    if active || hover { PAPER } else { SECONDARY },
                );
                p.rect_stroke(
                    rect,
                    0.,
                    (1., if hover { PAPER } else { Color32::from_gray(51) }),
                    StrokeKind::Inside,
                );
                if active {
                    p.rect_filled(
                        Rect::from_min_size(rect.left_top(), vec2(rect.width(), 2.)),
                        0.,
                        GREEN,
                    );
                    let mark = rect.right_top() + vec2(-12., 13.);
                    p.rect_filled(Rect::from_center_size(mark, vec2(16., 16.)), 0., INK);
                    symbol_at(p, mark, Icon::Check, GREEN, 13.);
                }
            }
        });
    }
}

fn choice(ui: &mut Ui, value: &mut bool, labels: [&str; 2]) {
    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 2.;
        for (name, mode, width) in [(labels[0], false, 112.), (labels[1], true, 92.)] {
            if forms::segment(ui, name, width, *value == mode).clicked() {
                *value = mode;
            }
        }
    });
}

pub(super) fn controls(ui: &mut Ui, logo: &TextureHandle, root: &Path, save: bool) {
    let mut s = state(ui.ctx());
    let old = s.prefs;
    scene_picker(ui, logo, &mut s.prefs.canvas);
    ui.add_space(5.);
    forms::section(ui, "Interface");
    forms::row(
        ui,
        "Interface density",
        "Spacing between controls and messages.",
        206.,
        |ui| choice(ui, &mut s.prefs.compact, ["Comfortable", "Compact"]),
    );
    forms::row(
        ui,
        "Motion",
        if s.system_reduced {
            "Reduce Motion is on in macOS Accessibility."
        } else {
            "Movement in the chat scene and transitions."
        },
        206.,
        |ui| {
            choice(
                ui,
                &mut s.prefs.reduced_motion,
                ["System default", "Reduced"],
            )
        },
    );
    if old != s.prefs {
        s.temporary = !save || s.prefs.write(root).is_err();
        apply(ui.ctx(), s);
    }
    if !save || s.temporary {
        ui.weak("Appearance changes here apply only to this launch.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appearance_is_per_profile_and_shared_by_viewports() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let ctx = Context::default();
        assert!(compact(&ctx));
        for canvas in [
            Canvas::Ridgeline,
            Canvas::Meadow,
            Canvas::Fireflies,
            Canvas::Cells,
            Canvas::Mascot,
            Canvas::Logo,
        ] {
            let prefs = Preferences {
                compact: false,
                reduced_motion: true,
                canvas,
            };
            prefs.write(a.path()).unwrap();
            assert_eq!(Preferences::read(a.path()).unwrap(), prefs);
            assert_eq!(Preferences::read(b.path()).unwrap(), Preferences::default());
            apply(
                &ctx,
                State {
                    prefs,
                    ..Default::default()
                },
            );
            assert!(!compact(&ctx));
            assert!(reduced_motion(&ctx));
            assert_eq!(ctx.global_style().animation_time, 0.);
        }
        apply(
            &ctx,
            State {
                system_reduced: true,
                ..Default::default()
            },
        );
        assert!(reduced_motion(&ctx));
        apply(&ctx, State::default());
        assert!(!reduced_motion(&ctx));
        assert_eq!(ctx.global_style().spacing.button_padding, vec2(7., 3.));
        assert_eq!(ctx.global_style().spacing.item_spacing, vec2(6., 4.));
    }

    #[cfg(unix)]
    #[test]
    fn appearance_rejects_a_redirected_file() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("other");
        std::fs::write(&file, "untouched").unwrap();
        std::os::unix::fs::symlink(&file, root.path().join(FILE)).unwrap();
        assert!(Preferences::read(root.path()).is_err());
        assert!(Preferences::default().write(root.path()).is_err());
        assert_eq!(std::fs::read_to_string(file).unwrap(), "untouched");
    }
}
