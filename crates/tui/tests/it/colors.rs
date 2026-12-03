use pixy_tui::colors::{
    Color, OklchChannels, TerminalColorMode, TextAttributes, TextStyle, color_to_hex,
    color_to_okhsl, color_to_rgb, indexed_color, okhsl_color, oklch_color, parse_color, rgb_color,
    style_text,
};
use pixy_tui::terminal_colors::RgbColor;

fn rgb(r: f64, g: f64, b: f64) -> RgbColor {
    RgbColor { r, g, b }
}

#[test]
fn parses_hex_and_oklch_colors_and_rejects_everything_else() {
    assert_eq!(
        parse_color("#abc"),
        Ok(Color::Rgb(rgb(170.0, 187.0, 204.0)))
    );
    assert_eq!(
        parse_color("oklch(62% 0.1 200)"),
        Ok(Color::Oklch(OklchChannels {
            l: 0.62,
            c: 0.1,
            h: 200.0
        }))
    );
    assert!(parse_color("").unwrap_err().contains("Invalid color value"));
    assert!(
        parse_color("red")
            .unwrap_err()
            .contains("Invalid color value")
    );
}

#[test]
fn gamut_maps_oklch_to_srgb_including_the_lightness_limits() {
    let color = |l, c, h| color_to_rgb(oklch_color(l, c, h).unwrap());
    assert_eq!(color(0.627955, 0.257683, 29.2339), rgb(255.0, 0.0, 0.0));
    assert_eq!(color(1.0, 0.3, 150.0), rgb(255.0, 255.0, 255.0));
    assert_eq!(color(0.0, 0.3, 150.0), rgb(0.0, 0.0, 0.0));
}

#[test]
fn parses_okhsl_colors_and_round_trips_them() {
    assert_eq!(
        parse_color("okhsl(29.23 100% 56.8%)"),
        rgb_color(255.0, 0.0, 0.0)
    );
    assert_eq!(
        parse_color("OKHSL(250deg 60% 55%)"),
        okhsl_color(250.0, 0.6, 0.55)
    );
    assert!(
        parse_color("okhsl(250 160% 55%)")
            .unwrap_err()
            .contains("s must be between 0 and 1")
    );
    for hex in ["#4f8eb3", "#20242a", "#f8f9fa"] {
        let channels = color_to_okhsl(parse_color(hex).unwrap());
        let color = okhsl_color(channels.h, channels.s, channels.l).unwrap();
        assert_eq!(color_to_hex(color), hex);
    }
}

#[test]
fn styles_text_and_closes_sequences_in_reverse_order() {
    let style = TextStyle {
        attributes: TextAttributes {
            bold: true,
            italic: true,
            ..TextAttributes::default()
        },
        fg: Some(rgb_color(18.0, 52.0, 86.0).unwrap()),
        bg: Some(indexed_color(9.0).unwrap()),
    };
    assert_eq!(
        style_text("Ready", style, TerminalColorMode::Truecolor),
        "\x1b[38;2;18;52;86m\x1b[48;5;9m\x1b[1m\x1b[3mReady\x1b[23m\x1b[22m\x1b[49m\x1b[39m"
    );
    let plain = TextStyle {
        fg: Some(rgb_color(18.0, 52.0, 86.0).unwrap()),
        ..TextStyle::default()
    };
    let text = style_text("Ready", plain, TerminalColorMode::Ansi256);
    let inner = text
        .strip_prefix("\x1b[38;5;")
        .and_then(|rest| rest.strip_suffix("Ready\x1b[39m"))
        .expect("256-color foreground sequence");
    let code = inner.strip_suffix('m').expect("sequence terminator");
    assert!(!code.is_empty() && code.bytes().all(|byte| byte.is_ascii_digit()));
}
