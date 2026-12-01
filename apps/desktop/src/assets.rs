//! Application asset source (original MDI icons, provider logos, number font) layered over
//! the `gpui-kit` asset bundle.
use std::borrow::Cow;

use gpui_kit::{App, AssetSource, Result, SharedString};

static APP_ASSETS: include_dir::Dir<'_> = include_dir::include_dir!("$CARGO_MANIFEST_DIR/assets");

const NUMBER_FONT_TTF: &[u8] = include_bytes!("../assets/fonts/HFKos-R.ttf");

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(file) = APP_ASSETS.get_file(path) {
            return Ok(Some(Cow::Borrowed(file.contents())));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut entries = gpui_kit::assets::Assets.list(path)?;
        if let Some(dir) = APP_ASSETS.get_dir(path) {
            entries.extend(
                dir.files()
                    .map(|file| SharedString::from(file.path().to_string_lossy().into_owned())),
            );
        }
        Ok(entries)
    }
}

/// Registers fonts bundled with the original desktop UI.
pub fn register_fonts(cx: &mut App) {
    if let Err(error) = cx
        .text_system()
        .add_fonts(vec![Cow::Borrowed(NUMBER_FONT_TTF)])
    {
        tracing::warn!(%error, "failed to register bundled number font");
    }
}

/// Path of an original MDI icon (`assets/mdi/<name>.svg`).
pub fn mdi(name: &str) -> SharedString {
    SharedString::from(format!("mdi/{name}.svg"))
}
