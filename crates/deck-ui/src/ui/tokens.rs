// 生成したファイル。直接直さない。
// design/tokens.json を直し、`just tokens` で生成し直す。

/// 色の組。値は 0xRRGGBB。
pub struct Colors {
    pub surface_page: u32,
    pub surface_bar: u32,
    pub surface_panel: u32,
    pub surface_control: u32,
    pub surface_sunken: u32,
    pub surface_hover: u32,
    pub ink: u32,
    pub ink_muted: u32,
    pub ink_subtle: u32,
    pub link: u32,
    pub line: u32,
    pub line_strong: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub info: u32,
    pub info_fill: u32,
    pub violet: u32,
    pub violet_fill: u32,
    pub warn: u32,
    pub warn_fill: u32,
    pub warn_line: u32,
    pub ok: u32,
    pub ok_fill: u32,
    pub danger: u32,
    pub danger_fill: u32,
    pub idle: u32,
    pub idle_fill: u32,
    pub neutral_fill: u32,
    pub teal: u32,
    pub orange: u32,
}

pub const DARK: Colors = Colors {
    surface_page: 0x0E1521,
    surface_bar: 0x111A28,
    surface_panel: 0x172131,
    surface_control: 0x222F41,
    surface_sunken: 0x0B121D,
    surface_hover: 0x2E4156,
    ink: 0xE2EAF6,
    ink_muted: 0xBAC6DA,
    ink_subtle: 0x91A5BD,
    link: 0x85C1FF,
    line: 0x2C394D,
    line_strong: 0x43546E,
    accent: 0x1E6766,
    on_accent: 0xF2FBFA,
    info: 0x6FB2FF,
    info_fill: 0x192A3F,
    violet: 0xBB9FFF,
    violet_fill: 0x29223E,
    warn: 0xF8C468,
    warn_fill: 0x312717,
    warn_line: 0x8D7243,
    ok: 0x68EBA0,
    ok_fill: 0x142B23,
    danger: 0xF87D73,
    danger_fill: 0x311A21,
    idle: 0xA79DC4,
    idle_fill: 0x20202F,
    neutral_fill: 0x1A212C,
    teal: 0x3FBF9F,
    orange: 0xD29461,
};

pub const LIGHT: Colors = Colors {
    surface_page: 0xF3F5F9,
    surface_bar: 0xFFFFFF,
    surface_panel: 0xFFFFFF,
    surface_control: 0xE4E9F1,
    surface_sunken: 0xFFFFFF,
    surface_hover: 0xD5DCE6,
    ink: 0x141B27,
    ink_muted: 0x445066,
    ink_subtle: 0x5B697F,
    link: 0x1C5FA8,
    line: 0xD5DCE6,
    line_strong: 0xBCC6D4,
    accent: 0x1E6766,
    on_accent: 0xFFFFFF,
    info: 0x1C5FA8,
    info_fill: 0xEFF4F9,
    violet: 0x5B3FB0,
    violet_fill: 0xF4F2F9,
    warn: 0x8A5A00,
    warn_fill: 0xFBEFCC,
    warn_line: 0xD9B455,
    ok: 0x1F7A42,
    ok_fill: 0xE6F2E9,
    danger: 0xA3261C,
    danger_fill: 0xFBE9E7,
    idle: 0x5F5480,
    idle_fill: 0xF4F3F6,
    neutral_fill: 0xF4F5F6,
    teal: 0x12705C,
    orange: 0x8F5320,
};

pub mod space {
    pub const S1: f32 = 2.0;
    pub const S2: f32 = 4.0;
    pub const S3: f32 = 6.0;
    pub const S4: f32 = 8.0;
    pub const S5: f32 = 12.0;
    pub const S6: f32 = 16.0;
}

pub mod text {
    pub const XS: f32 = 11.0;
    pub const SM: f32 = 13.0;
    pub const MD: f32 = 15.0;
    pub const LG: f32 = 17.0;
    pub const XL: f32 = 19.0;
}

pub mod leading {
    pub const TIGHT: f32 = 1.2;
    pub const NORMAL: f32 = 1.45;
}

pub mod weight {
    pub const NORMAL: f32 = 400.0;
    pub const STRONG: f32 = 600.0;
}

pub mod radius {
    pub const CHIP: f32 = 4.0;
    pub const CONTROL: f32 = 6.0;
    pub const CARD: f32 = 8.0;
    pub const FRAME: f32 = 16.0;
    pub const SHEET: f32 = 16.0;
}

pub mod border {
    pub const HAIR: f32 = 1.0;
    pub const PLATE: f32 = 1.5;
    pub const STRONG: f32 = 2.0;
    pub const ACCENT: f32 = 3.0;
}

pub mod size {
    pub const CONTROL: f32 = 30.0;
    pub const BUTTON_MIN: f32 = 120.0;
    pub const BADGE: f32 = 20.0;
    pub const ENTRY: f32 = 34.0;
    pub const DOT_SM: f32 = 8.0;
    pub const DOT_MD: f32 = 10.0;
    pub const DOT_LG: f32 = 14.0;
    pub const GLYPH: f32 = 18.0;
    pub const ICON_SM: f32 = 24.0;
    pub const ICON_LG: f32 = 40.0;
    pub const THUMB_W: f32 = 72.0;
    pub const THUMB_H: f32 = 48.0;
    pub const DRAFT_MIN: f32 = 112.0;
}

pub mod width {
    pub const LABEL: f32 = 200.0;
    pub const COLUMN: f32 = 250.0;
    pub const LIST: f32 = 380.0;
    pub const DETAIL: f32 = 580.0;
    pub const READ: f32 = 860.0;
}

pub mod mix {
    pub const BORDER: f32 = 0.85;
    pub const BORDER_SOFT: f32 = 0.65;
    pub const BORDER_FAINT: f32 = 0.45;
    pub const TINT: f32 = 0.12;
    pub const KIND_WEAK: f32 = 0.5;
    pub const KIND_LIGHT: f32 = 0.07;
}

pub mod glass {
    pub const SATURATE: f32 = 1.6;
}

pub mod blur {
    pub const FRAME: f32 = 24.0;
    pub const SHEET: f32 = 24.0;
}
