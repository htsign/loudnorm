// GUI subsystem on Windows in every build, so no console window opens on start.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod apply;
mod core;
mod ffmpeg;
mod lossless;
mod self_update;
mod settings;
mod update;

use std::path::PathBuf;

use rayon::prelude::*;

/// Window icon; also the 256 px entry of `assets/icon.ico`.
const ICON_PNG: &[u8] = include_bytes!("../assets/icon-256.png");

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--cli") {
        // A GUI-subsystem process has no console; reuse the one of the shell that started us, if any.
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS);
        }
        return cli(&args[2..]);
    }
    let (st, msg) = settings::Settings::load();
    let icon = eframe::icon_data::from_png_bytes(ICON_PNG)?;
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([st.window_width, st.window_height])
            .with_maximized(st.window_maximized)
            .with_min_inner_size([760.0, 480.0])
            .with_title("loudnorm")
            // Wayland compositors ignore the window icon and look the icon up from the .desktop file named after this ID.
            .with_app_id("loudnorm")
            .with_icon(icon),
        ..Default::default()
    };
    eframe::run_native("loudnorm", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, st, msg)))))
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Headless mode for scripting and tests:
/// `--cli <dir> [--method reencode|lossless|tags] [--tol dB] [--mp3 cbr320|cbr256|v0] [--out DIR] [--jobs N] [--sample-peak] [--target median|mean|trimmed_mean|min_change|custom] [--custom LUFS] [--apply]`
fn cli(args: &[String]) -> anyhow::Result<()> {
    let root = PathBuf::from(args.first().ok_or_else(|| anyhow::anyhow!("フォルダを指定してください"))?);
    let get = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let method = match get("--method").as_deref() {
        Some("lossless") => core::Method::Lossless,
        Some("tags") => core::Method::Tags,
        _ => core::Method::Reencode,
    };
    let po = core::PlanOptions {
        method,
        tolerance: get("--tol").and_then(|s| s.parse().ok()).unwrap_or(1.0),
        peak_ceiling: -1.0,
        limit_peak: true,
        lossless_fallback_reencode: args.iter().any(|a| a == "--fallback"),
        target: get("--target").as_deref().and_then(core::Target::from_key).unwrap_or(core::Target::Median),
        custom_target: get("--custom").and_then(|s| s.parse().ok()).unwrap_or(-16.0),
    };
    let ff = ffmpeg::Ffmpeg::locate(None).ok();
    let jobs = get("--jobs").and_then(|s| s.parse::<usize>().ok()).unwrap_or_else(settings::default_jobs);
    rayon::ThreadPoolBuilder::new().num_threads(jobs).build_global()?;
    let true_peak = !args.iter().any(|a| a == "--sample-peak");
    let t0 = std::time::Instant::now();
    let mut tracks = core::scan(&root);
    tracks.par_iter_mut().for_each(|t| {
        match core::analyze(&t.path, ff.as_ref(), true_peak) {
            Ok((l, p)) => {
                t.loudness = Some(l);
                t.peak_db = Some(p);
            }
            Err(e) => t.error = Some(format!("{e:#}")),
        }
        t.has_rg = core::has_replaygain(&t.path);
    });
    eprintln!("analysis: {} files in {:.2}s ({} threads)", tracks.len(), t0.elapsed().as_secs_f64(), rayon::current_num_threads());
    let st = core::plan(&mut tracks, &po);
    if let Some(st) = &st {
        println!(
            "target\t{:.2}\tmedian {:.2} mean {:.2} trimmed {:.2} min_change {:.2} (kept {}/{}) q1 {:.2} q3 {:.2} sd {:.2}",
            st.target, st.median, st.mean, st.trimmed_mean, st.min_change, st.min_change_kept, st.n, st.q1, st.q3, st.stdev
        );
    }
    let ao = apply::ApplyOptions {
        output: match get("--out") {
            Some(d) => apply::Output::Folder(PathBuf::from(d)),
            None => apply::Output::InPlace { backup: root.join(core::BACKUP_DIR) },
        },
        keep_mtime: true,
        mp3: match get("--mp3").as_deref() {
            Some("cbr256") => apply::Mp3Encode::Cbr256,
            Some("v0") => apply::Mp3Encode::V0,
            _ => apply::Mp3Encode::Cbr320,
        },
        aac_kbps: 256,
        vorbis_q: 8,
    };
    let doit = args.iter().any(|a| a == "--apply");
    let t1 = std::time::Instant::now();
    let statuses: Vec<String> = tracks
        .par_iter()
        .map(|t| {
            if doit && t.action.changes_file() {
                match apply::apply(t, ff.as_ref(), &ao) {
                    Ok(m) => m,
                    Err(e) => format!("ERROR {e:#}"),
                }
            } else {
                String::new()
            }
        })
        .collect();
    if doit {
        eprintln!("apply: {:.2}s", t1.elapsed().as_secs_f64());
    }
    for (t, status) in tracks.iter().zip(statuses) {
        println!(
            "{}\t{}\t{}\t{}\t{:+.2}\t{}\t{}\t{}{}",
            t.rel.display(),
            t.format.label(),
            t.loudness.map(|l| format!("{l:.2}")).unwrap_or("-".into()),
            t.peak_db.map(|l| format!("{l:.2}")).unwrap_or("-".into()),
            t.gain,
            t.action.label(),
            t.note,
            status,
            t.error.as_ref().map(|e| format!(" [{e}]")).unwrap_or_default()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICON_ICO: &[u8] = include_bytes!("../assets/icon.ico");
    const ICON_ICNS: &[u8] = include_bytes!("../assets/icon.icns");

    /// Splits an .ico into (size in px, image data) per directory entry; a width byte of 0 means 256.
    fn ico_entries(ico: &[u8]) -> Vec<(u32, &[u8])> {
        let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
        (0..count)
            .map(|i| {
                let e = &ico[6 + 16 * i..6 + 16 * (i + 1)];
                let size = if e[0] == 0 { 256 } else { u32::from(e[0]) };
                let len = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
                let off = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
                (size, &ico[off..off + len])
            })
            .collect()
    }

    /// Splits an .icns into (OSType, image data) per entry. Numbers are big-endian and lengths include the 8-byte header.
    fn icns_entries(icns: &[u8]) -> Vec<(String, &[u8])> {
        assert_eq!(&icns[..4], b"icns");
        let total = u32::from_be_bytes([icns[4], icns[5], icns[6], icns[7]]) as usize;
        assert_eq!(total, icns.len(), "the header length must cover the whole file");
        let mut entries = Vec::new();
        let mut at = 8;
        while at < icns.len() {
            let len = u32::from_be_bytes([icns[at + 4], icns[at + 5], icns[at + 6], icns[at + 7]]) as usize;
            entries.push((String::from_utf8(icns[at..at + 4].to_vec()).unwrap(), &icns[at + 8..at + len]));
            at += len;
        }
        assert_eq!(at, icns.len(), "the last entry must end exactly at the end of the file");
        entries
    }

    #[test]
    fn embedded_window_icon_decodes_to_256px_square() {
        let icon = eframe::icon_data::from_png_bytes(ICON_PNG).expect("icon-256.png must decode");

        assert_eq!((icon.width, icon.height), (256, 256));
    }

    #[test]
    fn exe_icon_has_every_size_windows_picks_from() {
        let mut sizes: Vec<u32> = ico_entries(ICON_ICO).iter().map(|(size, _)| *size).collect();
        sizes.sort_unstable();

        assert_eq!(sizes, [16, 20, 24, 32, 40, 48, 64, 256]);
    }

    #[test]
    fn exe_icon_entries_are_png_of_their_listed_size() {
        for (size, data) in ico_entries(ICON_ICO) {
            assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n", "{size} px entry must be a PNG");
            let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
            let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
            assert_eq!((width, height), (size, size), "{size} px entry has a different PNG size");
        }
    }

    #[test]
    fn exe_icon_256px_entry_is_the_window_icon() {
        let entries = ico_entries(ICON_ICO);

        let (_, png) = entries.iter().find(|(size, _)| *size == 256).expect("256 px entry");
        assert_eq!(*png, ICON_PNG);
    }

    #[test]
    fn app_bundle_icon_has_png_entries_of_the_size_their_type_names() {
        let mut got: Vec<(String, u32)> = icns_entries(ICON_ICNS)
            .iter()
            .map(|(kind, data)| {
                assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n", "{kind} must be a PNG");
                let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
                let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
                assert_eq!(width, height, "{kind} must be square");
                (kind.clone(), width)
            })
            .collect();
        got.sort();

        // ic07-ic10 are 128-512 pt at 1x (ic10 is 512 pt at 2x); ic11-ic14 are 16-256 pt at 2x.
        let want = [("ic07", 128), ("ic08", 256), ("ic09", 512), ("ic10", 1024), ("ic11", 32), ("ic12", 64), ("ic13", 256), ("ic14", 512)];
        assert_eq!(got, want.map(|(kind, px)| (kind.to_string(), px)));
    }

    #[test]
    fn app_bundle_icon_256px_entries_are_the_window_icon() {
        let entries = icns_entries(ICON_ICNS);

        for want in ["ic08", "ic13"] {
            let (_, png) = entries.iter().find(|(kind, _)| kind == want).unwrap_or_else(|| panic!("{want} entry"));
            assert_eq!(*png, ICON_PNG, "{want} must be the window icon");
        }
    }

    // A font embedded in the binary would need a license notice; the on-screen fonts come from the OS.
    // Only `vendor/` is checked: the sources of dependencies from crates.io are not in the repository.
    const FONT_EXTENSIONS: [&str; 5] = ["ttf", "otf", "ttc", "woff", "woff2"];

    // First four bytes of TrueType / OpenType / TrueType Collection / WOFF / WOFF2 files.
    const FONT_MAGICS: [&[u8; 4]; 6] = [b"\x00\x01\x00\x00", b"OTTO", b"true", b"ttcf", b"wOFF", b"wOF2"];

    /// Whether the bytes start with the magic of a font file, whatever the file is called.
    fn has_font_magic(bytes: &[u8]) -> bool {
        bytes.len() >= 4 && FONT_MAGICS.iter().any(|m| bytes[..4] == **m)
    }

    fn vendor_files() -> Vec<std::path::PathBuf> {
        walkdir::WalkDir::new(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor"))
            .into_iter()
            .map(|e| e.expect("vendor/ must be readable"))
            .filter(|e| e.file_type().is_file())
            .map(|e| e.into_path())
            .collect()
    }

    /// Whether the Rust source has an `include_bytes!` of a font file, wherever it breaks lines or puts spaces.
    fn embeds_font(source: &str) -> bool {
        let compact: String = source.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
        compact.split("include_bytes!(").skip(1).any(|rest| {
            // A raw string is `r"..."` or `r#"..."#` with any number of `#`; a normal string has no prefix.
            let (hashes, body) = match rest.strip_prefix('r') {
                Some(raw) => {
                    let body = raw.trim_start_matches('#');
                    (&raw[..raw.len() - body.len()], body)
                }
                None => ("", rest),
            };
            let Some(body) = body.strip_prefix('"') else { return false };
            let path = body.split(&format!("\"{hashes}")).next().unwrap_or_default();
            FONT_EXTENSIONS.iter().any(|f| path.ends_with(&format!(".{f}")))
        })
    }

    #[test]
    fn vendored_crates_have_no_font_files() {
        let is_font = |path: &std::path::Path| {
            let by_extension = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| FONT_EXTENSIONS.iter().any(|f| e.eq_ignore_ascii_case(f)));
            let bytes = std::fs::read(path).expect("vendored files must be readable");
            by_extension || has_font_magic(&bytes)
        };

        let fonts: Vec<_> = vendor_files().into_iter().filter(|p| is_font(p)).collect();

        assert!(fonts.is_empty(), "font files under vendor/: {fonts:?}");
    }

    #[test]
    fn the_magics_of_truetype_opentype_ttc_and_woff_are_detected() {
        for magic in [&b"\x00\x01\x00\x00"[..], b"OTTO", b"true", b"ttcf", b"wOFF", b"wOF2"] {
            let mut bytes = magic.to_vec();
            bytes.extend_from_slice(b"rest of the file");

            assert!(has_font_magic(&bytes), "{magic:?}");
        }
    }

    #[test]
    fn bytes_that_are_not_a_font_are_not_detected_by_magic() {
        assert!(!has_font_magic(b"# README\n"));
        assert!(!has_font_magic(b"OTT"));
        assert!(!has_font_magic(b""));
        assert!(!has_font_magic(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn vendored_sources_do_not_embed_fonts() {
        let embedding: Vec<_> = vendor_files()
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "rs"))
            .filter(|p| embeds_font(&std::fs::read_to_string(p).expect("vendored sources must be UTF-8")))
            .collect();

        assert!(embedding.is_empty(), "sources under vendor/ that embed a font: {embedding:?}");
    }

    #[test]
    fn include_bytes_of_a_font_is_detected_on_one_line() {
        assert!(embeds_font("static F: &[u8] = include_bytes!(\"../fonts/Cantarell-Regular.ttf\");"));
    }

    #[test]
    fn include_bytes_of_a_font_is_detected_across_lines() {
        assert!(embeds_font("static F: &[u8] = include_bytes!(\n    \"../fonts/Cantarell-Regular.TTF\"\n);"));
    }

    #[test]
    fn include_bytes_of_a_font_is_detected_in_raw_strings() {
        assert!(embeds_font("static F: &[u8] = include_bytes!(r\"../fonts/Cantarell-Regular.ttf\");"));
        assert!(embeds_font("static F: &[u8] = include_bytes!(r#\"../fonts/Cantarell-Regular.ttf\"#);"));
        assert!(embeds_font("static F: &[u8] = include_bytes!(\n    r##\"../fonts/Cantarell-Regular.otf\"##\n);"));
    }

    #[test]
    fn include_bytes_of_a_non_font_is_not_detected() {
        assert!(!embeds_font("static D: &[u8] = include_bytes!(\"../data/table.bin\"); // not a .ttf"));
    }

    /// Problems that would let the crates.io `sctk-adwaita` (which embeds Cantarell) back in, from the text of a Cargo.lock.
    /// Lines are compared one by one so that CRLF checkouts (Windows autocrlf) work as well.
    fn sctk_adwaita_lock_problems(lock: &str) -> Vec<String> {
        let mut problems = Vec::new();
        let mut sections: Vec<Vec<&str>> = Vec::new();
        for line in lock.lines() {
            if line.starts_with("[[") {
                sections.push(Vec::new());
            }
            if let Some(section) = sections.last_mut() {
                section.push(line);
            }
        }

        if sections.iter().any(|s| s[0] == "[[patch.unused]]") {
            problems.push("[[patch.unused]] exists: a [patch] entry is not used".to_string());
        }
        let ours: Vec<_> = sections.iter().filter(|s| s[0] == "[[package]]" && s.contains(&"name = \"sctk-adwaita\"")).collect();
        if ours.is_empty() {
            problems.push("sctk-adwaita is not in the lock file".to_string());
        }
        if ours.iter().any(|s| s.iter().any(|l| l.starts_with("source = "))) {
            problems.push("sctk-adwaita comes from a registry, not from vendor/".to_string());
        }
        problems
    }

    #[test]
    fn sctk_adwaita_comes_only_from_the_vendored_fork() {
        let lock = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.lock")).expect("Cargo.lock must be readable");

        assert_eq!(sctk_adwaita_lock_problems(&lock), Vec::<String>::new());
    }

    #[test]
    fn sctk_adwaita_from_a_registry_is_reported() {
        let lock = "[[package]]\nname = \"sctk-adwaita\"\nversion = \"0.10.1\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";

        assert_eq!(sctk_adwaita_lock_problems(lock), ["sctk-adwaita comes from a registry, not from vendor/"]);
    }

    #[test]
    fn a_lock_without_sctk_adwaita_is_reported() {
        let lock = "[[package]]\nname = \"winit\"\nversion = \"0.30.13\"\n";

        assert_eq!(sctk_adwaita_lock_problems(lock), ["sctk-adwaita is not in the lock file"]);
    }

    #[test]
    fn an_unused_patch_entry_is_reported() {
        let lock = "[[package]]\nname = \"sctk-adwaita\"\nversion = \"0.10.1\"\n\n[[patch.unused]]\nname = \"sctk-adwaita\"\nversion = \"0.10.1\"\n";

        assert_eq!(sctk_adwaita_lock_problems(lock), ["[[patch.unused]] exists: a [patch] entry is not used"]);
    }

    #[test]
    fn a_vendored_sctk_adwaita_with_crlf_line_endings_passes() {
        let lock = "[[package]]\r\nname = \"sctk-adwaita\"\r\nversion = \"0.10.1\"\r\ndependencies = [\r\n \"log\",\r\n]\r\n";

        assert_eq!(sctk_adwaita_lock_problems(lock), Vec::<String>::new());
    }
}
