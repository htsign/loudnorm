//! Title renderer using ab_glyph.
//!
//! Requires no dynamically linked dependencies.
//!
//! Draws no title text if the system font doesn't work: the embedded fallback font
//! (Cantarell-Regular.ttf, SIL Open Font Licence v1.1) of the published crate is removed,
//! so that no font is embedded in the binary.
use crate::title::{config, font_preference::FontPreference};
use ab_glyph::{point, Font, FontRef, Glyph, PxScale, PxScaleFont, ScaleFont, VariableFont};
use std::{fs::File, process::Command};
use tiny_skia::{Color, Pixmap, PremultipliedColorU8};

#[derive(Debug)]
pub struct AbGlyphTitleText {
    title: String,
    font: Option<(memmap2::Mmap, FontPreference)>,
    original_px_size: f32,
    size: PxScale,
    color: Color,
    pixmap: Option<Pixmap>,
}

impl AbGlyphTitleText {
    pub fn new(color: Color) -> Self {
        let font_pref = config::titlebar_font().unwrap_or_default();
        let font_pref_pt_size = font_pref.pt_size;
        let font = font_file_matching(&font_pref)
            .and_then(|f| mmap(&f))
            .map(|mmap| (mmap, font_pref));

        let size = parse_font(&font)
            .and_then(|f| f.pt_to_px_scale(font_pref_pt_size))
            .unwrap_or_else(|| {
                log::error!("no usable system font or invalid font units_per_em");
                PxScale { x: 17.6, y: 17.6 }
            });

        Self {
            title: <_>::default(),
            font,
            original_px_size: size.x,
            size,
            color,
            pixmap: None,
        }
    }

    pub fn update_scale(&mut self, scale: u32) {
        let new_scale = PxScale::from(self.original_px_size * scale as f32);
        if (self.size.x - new_scale.x).abs() > f32::EPSILON {
            self.size = new_scale;
            self.pixmap = self.render();
        }
    }

    pub fn update_title(&mut self, title: impl Into<String>) {
        let new_title = title.into();
        if new_title != self.title {
            self.title = new_title;
            self.pixmap = self.render();
        }
    }

    pub fn update_color(&mut self, color: Color) {
        if color != self.color {
            self.color = color;
            self.pixmap = self.render();
        }
    }

    pub fn pixmap(&self) -> Option<&Pixmap> {
        self.pixmap.as_ref()
    }

    /// Render returning the new `Pixmap`.
    fn render(&self) -> Option<Pixmap> {
        let font = parse_font(&self.font)?;
        let font = font.as_scaled(self.size);

        let glyphs = self.layout(&font);
        let last_glyph = glyphs.last()?;
        // + 2 because ab_glyph likes to draw outside of its area,
        // so we add 1px border around the pixmap
        let width = (last_glyph.position.x + font.h_advance(last_glyph.id)).ceil() as u32 + 2;
        let height = font.height().ceil() as u32 + 2;

        let mut pixmap = Pixmap::new(width, height)?;

        let pixels = pixmap.pixels_mut();

        for glyph in glyphs {
            if let Some(outline) = font.outline_glyph(glyph) {
                let bounds = outline.px_bounds();
                let left = bounds.min.x as u32;
                let top = bounds.min.y as u32;
                outline.draw(|x, y, c| {
                    // `ab_glyph` may return values greater than 1.0, but they are defined to be
                    // same as 1.0. For our purposes, we need to constrain this value.
                    let c = c.min(1.0);

                    // offset the index by 1, so it is in the center of the pixmap
                    let p_idx = (top + y + 1) * width + (left + x + 1);
                    let Some(pixel) = pixels.get_mut(p_idx as usize) else {
                        log::warn!("Ignoring out of range pixel (pixel id: {p_idx}");
                        return;
                    };

                    let old_alpha_u8 = pixel.alpha();

                    let new_alpha = c + (old_alpha_u8 as f32 / 255.0);
                    if let Some(px) = PremultipliedColorU8::from_rgba(
                        (self.color.red() * new_alpha * 255.0) as _,
                        (self.color.green() * new_alpha * 255.0) as _,
                        (self.color.blue() * new_alpha * 255.0) as _,
                        (new_alpha * 255.0) as _,
                    ) {
                        *pixel = px;
                    }
                })
            }
        }

        Some(pixmap)
    }

    /// Simple single-line glyph layout.
    fn layout(&self, font: &PxScaleFont<impl Font>) -> Vec<Glyph> {
        let mut caret = point(0.0, font.ascent());
        let mut last_glyph: Option<Glyph> = None;
        let mut target = Vec::new();
        for c in self.title.chars() {
            if c.is_control() {
                continue;
            }
            let mut glyph = font.scaled_glyph(c);
            if let Some(previous) = last_glyph.take() {
                caret.x += font.kern(previous.id, glyph.id);
            }
            glyph.position = caret;

            last_glyph = Some(glyph.clone());
            caret.x += font.h_advance(glyph.id);

            target.push(glyph);
        }
        target
    }
}

/// Parse the memmapped system font. `None` if there is none or it can't be parsed.
fn parse_font(sys_font: &Option<(memmap2::Mmap, FontPreference)>) -> Option<FontRef<'_>> {
    let (mmap, font_pref) = sys_font.as_ref()?;
    FontRef::try_from_slice(mmap)
        .map(|mut f| {
            // basic "bold" handling for variable fonts
            if font_pref
                .style
                .as_deref()
                .map_or(false, |s| s.eq_ignore_ascii_case("bold"))
            {
                f.set_variation(b"wght", 700.0);
            }
            f
        })
        .ok()
}

/// Font-config without dynamically linked dependencies
fn font_file_matching(pref: &FontPreference) -> Option<File> {
    let mut pattern = pref.name.clone();
    if let Some(style) = &pref.style {
        pattern.push(':');
        pattern.push_str(style);
    }
    Command::new("fc-match")
        .arg("-f")
        .arg("%{file}")
        .arg(&pattern)
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|path| File::open(path.trim()).ok())
}

fn mmap(file: &File) -> Option<memmap2::Mmap> {
    // Safety: System font files are not expected to be mutated during use
    unsafe { memmap2::Mmap::map(file).ok() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        sync::{Mutex, MutexGuard},
    };

    /// The tests replace `PATH` of the whole process, so they must not run at the same time.
    static PATH_LOCK: Mutex<()> = Mutex::new(());

    /// A `PATH` that holds only one directory, and that may have a fake `fc-match` in it.
    struct FakePath {
        _lock: MutexGuard<'static, ()>,
        dir: PathBuf,
        old: Option<std::ffi::OsString>,
    }

    impl FakePath {
        fn new(name: &str, fc_match_script: Option<&str>) -> Self {
            let lock = PATH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = std::env::temp_dir().join(format!("sctk-adwaita-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let old = std::env::var_os("PATH");
            std::env::set_var("PATH", &dir);
            let path = Self { _lock: lock, dir, old };
            if let Some(script) = fc_match_script {
                path.write_fc_match(script);
            }
            path
        }

        fn dir(&self) -> &Path {
            &self.dir
        }

        /// Writes (or overwrites) the fake `fc-match` with the shell script `script`.
        fn write_fc_match(&self, script: &str) {
            let exe = self.dir.join("fc-match");
            std::fs::write(&exe, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&exe, PermissionsExt::from_mode(0o755)).unwrap();
            // Without this, a fake that cannot be started (no execute bit, a `noexec` temp dir) would
            // make every scenario collapse into "fc-match is missing" and still pass.
            Command::new("fc-match").output().expect("the fake fc-match must be startable");
        }
    }

    impl Drop for FakePath {
        fn drop(&mut self) {
            match &self.old {
                Some(old) => std::env::set_var("PATH", old),
                None => std::env::remove_var("PATH"),
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Makes and draws a title the way the window frame does. It must not panic whatever the system font is.
    fn draw_title() {
        let mut title = AbGlyphTitleText::new(Color::BLACK);
        title.update_scale(2);
        title.update_title("loudnorm");
        title.update_color(Color::WHITE);
        let _ = title.pixmap();
    }

    #[test]
    fn title_does_not_panic_when_fc_match_is_missing() {
        let _path = FakePath::new("missing", None);

        assert!(font_file_matching(&FontPreference::default()).is_none());
        draw_title();
    }

    #[test]
    fn title_does_not_panic_when_fc_match_names_a_file_that_does_not_exist() {
        let _path = FakePath::new("nonexistent", Some("printf '%s' /nonexistent/font.ttf"));

        assert!(font_file_matching(&FontPreference::default()).is_none());
        draw_title();
    }

    #[test]
    fn title_does_not_panic_when_fc_match_names_a_file_that_is_not_a_font() {
        let path = FakePath::new("not-a-font", None);
        let not_a_font = path.dir().join("not-a-font.txt");
        std::fs::write(&not_a_font, "this is not a font").unwrap();
        path.write_fc_match(&format!("printf '%s' '{}'", not_a_font.display()));

        assert!(font_file_matching(&FontPreference::default()).is_some());
        draw_title();
    }

    #[test]
    fn title_does_not_panic_when_fc_match_names_a_directory() {
        // A directory can be opened but not memory-mapped.
        let path = FakePath::new("directory", None);
        path.write_fc_match(&format!("printf '%s' '{}'", path.dir().display()));

        assert!(font_file_matching(&FontPreference::default()).is_some());
        draw_title();
    }

    #[test]
    fn title_does_not_panic_when_fc_match_fails() {
        let _path = FakePath::new("fails", Some("exit 1"));

        assert!(font_file_matching(&FontPreference::default()).is_none());
        draw_title();
    }
}
