use gpui::WindowAppearance;
use objc2_app_kit::{
    NSAppearance, NSAppearanceName, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSAppearanceNameVibrantDark, NSAppearanceNameVibrantLight,
};

const APPEARANCES: [WindowAppearance; 4] = [
    WindowAppearance::Light,
    WindowAppearance::Dark,
    WindowAppearance::VibrantLight,
    WindowAppearance::VibrantDark,
];

pub(crate) fn native_appearance_name(appearance: WindowAppearance) -> &'static NSAppearanceName {
    // SAFETY: These are constants that AppKit sets before any of our code runs.
    unsafe {
        match appearance {
            WindowAppearance::Light => NSAppearanceNameAqua,
            WindowAppearance::Dark => NSAppearanceNameDarkAqua,
            WindowAppearance::VibrantLight => NSAppearanceNameVibrantLight,
            WindowAppearance::VibrantDark => NSAppearanceNameVibrantDark,
        }
    }
}

pub(crate) fn window_appearance_from_native(appearance: &NSAppearance) -> WindowAppearance {
    let name = appearance.name();
    APPEARANCES
        .into_iter()
        .find(|appearance| *name == *native_appearance_name(*appearance))
        .unwrap_or_else(|| {
            log::warn!("unknown appearance: {name}");
            WindowAppearance::Light
        })
}
