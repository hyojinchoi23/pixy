use pixy_identity::{ENV_HYPERLINKS, ENV_IMAGE_PROTOCOL, ENV_TRUE_COLOR};
use pixy_tui::native_platform::Platform;
use pixy_tui::terminal_image::{
    CapabilityOverrides, CellDimensions, ITerm2EncodeOptions, ITerm2Size, ImageDimensions,
    ImageProtocol, ImageRenderOptions, KittyEncodeOptions, KittyImageMetadata,
    TerminalCapabilities, TerminalImages, allocate_image_id, delete_all_kitty_images,
    delete_all_kitty_placements, delete_kitty_image, detect_capabilities, detect_capabilities_with,
    encode_iterm2, encode_kitty, hyperlink, is_image_line, path_to_file_url,
};
use pixy_tui::terminal_image::{ImageLineExtent, get_png_dimensions, strip_image_sequences};

use crate::virtual_terminal::FakeHost;

fn caps(env: &[(&str, &str)]) -> TerminalCapabilities {
    detect_capabilities(&FakeHost::with_env(env))
}

fn caps_with_probe(env: &[(&str, &str)], probe: bool) -> TerminalCapabilities {
    detect_capabilities_with(&FakeHost::with_env(env), &mut || probe)
}

fn expected(
    images: Option<ImageProtocol>,
    true_color: bool,
    hyperlinks: bool,
) -> TerminalCapabilities {
    TerminalCapabilities {
        images,
        true_color,
        hyperlinks,
    }
}

const TMUX: &str = "/tmp/tmux-1000/default,1234,0";

#[test]
fn should_detect_iterm2_image_escape_sequence_at_start_of_line() {
    assert!(is_image_line(
        "\x1b]1337;File=size=100,100;inline=1:base64encodeddata==\x07"
    ));
}

#[test]
fn should_detect_iterm2_image_escape_sequence_with_text_before_it() {
    assert!(is_image_line(
        "Some text \x1b]1337;File=size=100,100;inline=1:base64data==\x07 more text"
    ));
}

#[test]
fn should_detect_iterm2_image_escape_sequence_in_middle_of_long_line() {
    let line = format!(
        "Text before image...{}...text after",
        "\x1b]1337;File=inline=1:verylongbase64data=="
    );
    assert!(is_image_line(&line));
}

#[test]
fn should_detect_iterm2_image_escape_sequence_at_end_of_line() {
    assert!(is_image_line(
        "Regular text ending with \x1b]1337;File=inline=1:base64data==\x07"
    ));
}

#[test]
fn should_detect_minimal_iterm2_image_escape_sequence() {
    assert!(is_image_line("\x1b]1337;File=:\x07"));
}

#[test]
fn should_detect_kitty_image_escape_sequence_at_start_of_line() {
    assert!(is_image_line(
        "\x1b_Ga=T,f=100,t=f,d=base64data...\x1b\\\x1b_Gm=i=1;\x1b\\"
    ));
}

#[test]
fn should_detect_kitty_image_escape_sequence_with_text_before_it() {
    assert!(is_image_line(
        "Output: \x1b_Ga=T,f=100;data...\x1b\\\x1b_Gm=i=1;\x1b\\"
    ));
}

#[test]
fn should_detect_kitty_image_escape_sequence_with_padding() {
    assert!(is_image_line(
        "  \x1b_Ga=T,f=100...\x1b\\\x1b_Gm=i=1;\x1b\\  "
    ));
}

#[test]
fn should_detect_image_sequences_in_very_long_lines_304k_chars() {
    let line = format!(
        "Text prefix \x1b]1337;File=size=800,600;inline=1:{} suffix",
        "A".repeat(100).repeat(3000)
    );
    assert!(line.len() > 300_000);
    assert!(is_image_line(&line));
}

#[test]
fn should_detect_image_sequences_when_terminal_doesnt_support_images() {
    assert!(is_image_line(
        "Read image file [image/jpeg]\x1b]1337;File=inline=1:base64data==\x07"
    ));
}

#[test]
fn should_detect_image_sequences_with_ansi_codes_before_them() {
    assert!(is_image_line(
        "\x1b[31mError output \x1b]1337;File=inline=1:image==\x07"
    ));
}

#[test]
fn should_detect_image_sequences_with_ansi_codes_after_them() {
    assert!(is_image_line(
        "\x1b_Ga=T,f=100:data...\x1b\\\x1b_Gm=i=1;\x1b\\\x1b[0m reset"
    ));
}

#[test]
fn should_not_detect_images_in_plain_text_lines() {
    assert!(!is_image_line(
        "This is just a regular text line without any escape sequences"
    ));
}

#[test]
fn should_not_detect_images_in_lines_with_only_ansi_codes() {
    assert!(!is_image_line(
        "\x1b[31mRed text\x1b[0m and \x1b[32mgreen text\x1b[0m"
    ));
}

#[test]
fn should_not_detect_images_in_lines_with_cursor_movement_codes() {
    assert!(!is_image_line("\x1b[1A\x1b[2KLine cleared and moved up"));
}

#[test]
fn should_not_detect_images_in_lines_with_partial_iterm2_sequences() {
    assert!(!is_image_line(
        "Some text with ]1337;File but missing ESC at start"
    ));
}

#[test]
fn should_not_detect_images_in_lines_with_partial_kitty_sequences() {
    assert!(!is_image_line("Some text with _G but missing ESC at start"));
}

#[test]
fn should_not_detect_images_in_empty_lines() {
    assert!(!is_image_line(""));
}

#[test]
fn should_not_detect_images_in_lines_with_newlines_only() {
    assert!(!is_image_line("\n"));
    assert!(!is_image_line("\n\n"));
}

#[test]
fn should_detect_images_when_line_has_both_kitty_and_iterm2_sequences() {
    assert!(is_image_line(
        "Kitty: \x1b_Ga=T...\x1b\\\x1b_Gm=i=1;\x1b\\ iTerm2: \x1b]1337;File=inline=1:data==\x07"
    ));
}

#[test]
fn should_detect_image_in_line_with_multiple_text_and_image_segments() {
    assert!(is_image_line(
        "Start \x1b]1337;File=img1==\x07 middle \x1b]1337;File=img2==\x07 end"
    ));
}

#[test]
fn should_not_falsely_detect_image_in_line_with_file_path_containing_keywords() {
    assert!(!is_image_line("/path/to/File_1337_backup/image.jpg"));
}

#[test]
fn defaults_to_hyperlinks_false_for_unknown_terminals() {
    let detected = caps(&[]);
    assert!(!detected.hyperlinks);
    assert_eq!(detected.images, None);
}

#[test]
fn applies_environment_overrides() {
    assert_eq!(
        caps(&[
            (ENV_HYPERLINKS, "1"),
            (ENV_IMAGE_PROTOCOL, "kitty"),
            (ENV_TRUE_COLOR, "1")
        ]),
        expected(Some(ImageProtocol::Kitty), true, true)
    );
    assert_eq!(
        caps(&[
            ("TERM_PROGRAM", "iterm.app"),
            (ENV_HYPERLINKS, "0"),
            (ENV_IMAGE_PROTOCOL, "none"),
            (ENV_TRUE_COLOR, "0")
        ]),
        expected(None, false, false)
    );
}

#[test]
fn preserves_auto_detection_for_auto_environment_overrides() {
    assert_eq!(
        caps(&[
            ("TERM_PROGRAM", "ghostty"),
            (ENV_HYPERLINKS, "auto"),
            (ENV_IMAGE_PROTOCOL, "auto"),
            (ENV_TRUE_COLOR, "auto")
        ]),
        expected(Some(ImageProtocol::Kitty), true, true)
    );
}

#[test]
fn applies_and_clears_programmatic_overrides() {
    let host = FakeHost::with_env(&[
        (ENV_HYPERLINKS, "1"),
        (ENV_IMAGE_PROTOCOL, "kitty"),
        (ENV_TRUE_COLOR, "1"),
    ]);
    let mut images = TerminalImages::new();
    images.set_capability_overrides(CapabilityOverrides {
        images: Some(None),
        true_color: Some(false),
        hyperlinks: Some(false),
    });
    assert_eq!(images.get_capabilities(&host), expected(None, false, false));
    images.set_capability_overrides(CapabilityOverrides::default());
    assert_eq!(
        images.get_capabilities(&host),
        expected(Some(ImageProtocol::Kitty), true, true)
    );
}

#[test]
fn bypasses_the_tmux_probe_when_hyperlinks_are_overridden() {
    let host = FakeHost::with_env(&[
        ("TMUX", TMUX),
        (ENV_HYPERLINKS, "1"),
        (ENV_IMAGE_PROTOCOL, "kitty"),
    ]);
    let mut probed = false;
    let detected = detect_capabilities_with(&host, &mut || {
        probed = true;
        false
    });
    assert!(!probed);
    assert!(detected.hyperlinks);
    assert_eq!(detected.images, Some(ImageProtocol::Kitty));
}

#[test]
fn enables_hyperlinks_under_tmux_when_the_client_forwards_them() {
    let detected = caps_with_probe(&[("TMUX", TMUX), ("TERM_PROGRAM", "ghostty")], true);
    assert!(detected.hyperlinks);
    assert_eq!(detected.images, None);
}

#[test]
fn disables_hyperlinks_under_tmux_when_the_client_does_not_forward_them() {
    let detected = caps_with_probe(&[("TMUX", TMUX), ("TERM_PROGRAM", "ghostty")], false);
    assert!(!detected.hyperlinks);
    assert_eq!(detected.images, None);
}

#[test]
fn checks_tmux_capability_when_term_starts_with_tmux() {
    let env = [("TERM", "tmux-256color"), ("TERM_PROGRAM", "iterm.app")];
    let forwarded = caps_with_probe(&env, true);
    assert!(forwarded.hyperlinks);
    assert_eq!(forwarded.images, None);
    assert!(!caps_with_probe(&env, false).hyperlinks);
}

#[test]
fn probes_tmux_client_termfeatures_through_the_host() {
    let host = FakeHost::with_env(&[("TMUX", TMUX)]);
    assert!(!detect_capabilities(&host).hyperlinks);
    *host.tmux_features.borrow_mut() = Some("256, hyperlinks ,RGB".into());
    assert!(detect_capabilities(&host).hyperlinks);
    *host.tmux_features.borrow_mut() = Some("256,RGB".into());
    assert!(!detect_capabilities(&host).hyperlinks);
}

#[test]
fn forces_hyperlinks_false_when_term_starts_with_screen() {
    let detected = caps(&[("TERM", "screen-256color")]);
    assert!(!detected.hyperlinks);
    assert_eq!(detected.images, None);
}

#[test]
fn ignores_an_inherited_colorterm_under_screen() {
    assert!(
        !caps(&[
            ("TERM", "screen.xterm-256color"),
            ("COLORTERM", "truecolor")
        ])
        .true_color
    );
    assert!(caps(&[("TERM", "screen-direct")]).true_color);
}

#[test]
fn enables_hyperlinks_and_kitty_images_for_herdr() {
    let detected = caps(&[
        ("TERM_PROGRAM", "herdr"),
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
        ("KITTY_WINDOW_ID", "1"),
    ]);
    assert!(detected.hyperlinks);
    assert_eq!(detected.images, Some(ImageProtocol::Kitty));
    assert!(detected.true_color);
    assert!(!caps(&[("TERM_PROGRAM", "herdr"), (ENV_HYPERLINKS, "0")]).hyperlinks);
}

#[test]
fn enables_hyperlinks_without_images_for_rex() {
    let detected = caps(&[
        ("TERM_PROGRAM", "rex"),
        ("TERM", "xterm-256color"),
        ("KITTY_WINDOW_ID", "1"),
    ]);
    assert!(detected.hyperlinks);
    assert_eq!(detected.images, Some(ImageProtocol::Kitty));
    assert!(detected.true_color);
    assert!(!caps(&[("TERM_PROGRAM", "rex"), (ENV_HYPERLINKS, "0")]).hyperlinks);
}

#[test]
fn keeps_images_disabled_for_orca_without_an_image_capability_signal() {
    assert_eq!(caps(&[("TERM_PROGRAM", "Orca")]).images, None);
}

#[test]
fn enables_images_and_hyperlinks_for_orca_advertising_kitty_support() {
    let detected = caps(&[("TERM_PROGRAM", "Orca"), ("ORCA_IMAGE_PROTOCOL", "kitty")]);
    assert_eq!(detected.images, Some(ImageProtocol::Kitty));
    assert!(detected.true_color);
    assert!(detected.hyperlinks);
}

#[test]
fn enables_hyperlinks_for_ghostty() {
    assert!(caps(&[("TERM_PROGRAM", "ghostty")]).hyperlinks);
}

#[test]
fn does_not_disable_ghostty_images_solely_because_cmux_is_present() {
    let detected = caps(&[
        ("TERM_PROGRAM", "ghostty"),
        ("CMUX_WORKSPACE_ID", "workspace"),
    ]);
    assert_eq!(detected.images, Some(ImageProtocol::Kitty));
    assert!(detected.hyperlinks);
}

#[test]
fn enables_hyperlinks_for_kitty() {
    assert!(caps(&[("KITTY_WINDOW_ID", "1")]).hyperlinks);
}

#[test]
fn enables_hyperlinks_for_wezterm() {
    assert!(caps(&[("WEZTERM_PANE", "0")]).hyperlinks);
}

#[test]
fn enables_images_and_hyperlinks_for_warp_via_term_program() {
    let detected = caps(&[("TERM_PROGRAM", "WarpTerminal")]);
    assert_eq!(detected.images, Some(ImageProtocol::Kitty));
    assert!(detected.true_color);
    assert!(detected.hyperlinks);
}

#[test]
fn enables_images_and_hyperlinks_for_warp_via_warp_session_id() {
    let detected = caps(&[("WARP_SESSION_ID", "some-session-id")]);
    assert_eq!(detected.images, Some(ImageProtocol::Kitty));
    assert!(detected.true_color);
    assert!(detected.hyperlinks);
}

#[test]
fn enables_images_and_hyperlinks_for_warp_via_warp_terminal_session_uuid() {
    let detected = caps(&[(
        "WARP_TERMINAL_SESSION_UUID",
        "d0e1a2e5-7ca7-44cd-9037-ac7222011161",
    )]);
    assert_eq!(detected.images, Some(ImageProtocol::Kitty));
    assert!(detected.true_color);
    assert!(detected.hyperlinks);
}

#[test]
fn disables_images_for_warp_inside_tmux() {
    let detected = caps_with_probe(
        &[
            ("TERM_PROGRAM", "WarpTerminal"),
            ("TMUX", TMUX),
            ("TERM", "tmux-256color"),
        ],
        true,
    );
    assert_eq!(detected.images, None);
    assert!(detected.hyperlinks);
}

#[test]
fn enables_hyperlinks_for_iterm2() {
    assert!(caps(&[("TERM_PROGRAM", "iterm.app")]).hyperlinks);
}

#[test]
fn enables_hyperlinks_for_vscode() {
    assert!(caps(&[("TERM_PROGRAM", "vscode")]).hyperlinks);
}

#[test]
fn enables_hyperlinks_for_alacritty_without_term_program() {
    assert_eq!(
        caps(&[("TERM", "alacritty"), ("COLORTERM", "truecolor")]),
        expected(None, true, true)
    );
    assert_eq!(
        caps(&[
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
            ("ALACRITTY_WINDOW_ID", "1")
        ]),
        expected(None, true, true)
    );
}

#[test]
fn enables_alacritty_capabilities_for_zed() {
    assert_eq!(caps(&[("TERM_PROGRAM", "zed")]), expected(None, true, true));
}

#[test]
fn enables_truecolor_and_hyperlinks_for_windows_terminal_outside_multiplexers() {
    let detected = caps(&[("WT_SESSION", "session"), ("TERM", "xterm-256color")]);
    assert!(detected.true_color);
    assert!(detected.hyperlinks);
    assert_eq!(detected.images, None);
}

#[test]
fn enables_truecolor_without_hyperlinks_for_jetbrains_terminal() {
    let detected = caps(&[
        ("TERMINAL_EMULATOR", "JetBrains-JediTerm"),
        ("TERM", "xterm-256color"),
    ]);
    assert!(detected.true_color);
    assert!(!detected.hyperlinks);
    assert_eq!(detected.images, None);
}

#[test]
fn does_not_inherit_windows_terminal_truecolor_through_tmux() {
    let detected = caps_with_probe(
        &[
            ("WT_SESSION", "session"),
            ("TMUX", TMUX),
            ("TERM", "tmux-256color"),
        ],
        false,
    );
    assert!(!detected.true_color);
    assert!(!detected.hyperlinks);
    assert_eq!(detected.images, None);
}

#[test]
fn trusts_explicit_truecolor_hints_through_tmux() {
    let detected = caps_with_probe(
        &[
            ("COLORTERM", "truecolor"),
            ("TMUX", TMUX),
            ("TERM", "tmux-256color"),
        ],
        false,
    );
    assert!(detected.true_color);
    assert!(!detected.hyperlinks);
    assert_eq!(detected.images, None);
}

#[test]
fn detects_truecolor_from_direct_color_term_values() {
    assert!(caps_with_probe(&[("TERM", "xterm-direct")], false).true_color);
}

#[test]
fn treats_windows_consoles_as_truecolor_without_hyperlinks() {
    let host = FakeHost::new();
    host.platform.set(Platform::Win32);
    assert_eq!(detect_capabilities(&host), expected(None, true, false));
}

#[test]
fn includes_the_decoded_payload_size_in_osc_1337_metadata() {
    let sequence = encode_iterm2(
        "AAAA",
        &ITerm2EncodeOptions {
            width: Some(ITerm2Size::Cells(2.0)),
            height: Some(ITerm2Size::Text("auto".into())),
            ..ITerm2EncodeOptions::default()
        },
    );
    assert_eq!(
        sequence,
        "\x1b]1337;File=inline=1;size=3;width=2;height=auto:AAAA\x07"
    );
}

#[test]
fn counts_base64_padding_when_sizing_the_iterm2_payload() {
    assert!(encode_iterm2("QQ==", &ITerm2EncodeOptions::default()).contains(";size=1:"));
    assert!(encode_iterm2("QUI=", &ITerm2EncodeOptions::default()).contains(";size=2:"));
}

#[test]
fn allocates_ids_that_fit_a_signed_32_bit_integer() {
    assert_eq!(allocate_image_id(0.999_999_999_999), 0x7fff_ffff);
    assert_eq!(allocate_image_id(0.0), 1);
}

fn kitty_images(width_px: f64, height_px: f64) -> (TerminalImages, FakeHost) {
    let mut images = TerminalImages::new();
    images.set_capabilities(expected(Some(ImageProtocol::Kitty), true, true));
    images.set_cell_dimensions(CellDimensions {
        width_px,
        height_px,
    });
    (images, FakeHost::new())
}

fn dims(width_px: f64, height_px: f64) -> ImageDimensions {
    ImageDimensions {
        width_px,
        height_px,
    }
}

fn max_width(cells: f64) -> ImageRenderOptions {
    ImageRenderOptions {
        max_width_cells: Some(cells),
        ..ImageRenderOptions::default()
    }
}

#[test]
fn can_request_no_terminal_side_cursor_movement() {
    let sequence = encode_kitty(
        "AAAA",
        &KittyEncodeOptions {
            columns: Some(2.0),
            rows: Some(2.0),
            move_cursor: Some(false),
            ..KittyEncodeOptions::default()
        },
    );
    assert!(sequence.starts_with("\x1b_Ga=T,f=100,q=2,C=1,c=2,r=2;"));
}

#[test]
fn reads_explicit_placement_rows_without_registered_metadata() {
    let images = TerminalImages::new();
    let sequence = encode_kitty(
        "AAAA",
        &KittyEncodeOptions {
            columns: Some(2.0),
            rows: Some(3.0),
            move_cursor: Some(false),
            ..KittyEncodeOptions::default()
        },
    );
    assert_eq!(images.get_kitty_image_placement_rows(&sequence), Some(3.0));
}

#[test]
fn suppresses_kitty_replies_for_delete_commands() {
    assert_eq!(delete_kitty_image(42), "\x1b_Ga=d,d=I,i=42,q=2\x1b\\");
    assert_eq!(delete_all_kitty_images(), "\x1b_Ga=d,d=A,q=2\x1b\\");
    assert_eq!(delete_all_kitty_placements(), "\x1b_Ga=d,d=a,q=2\x1b\\");
}

#[test]
fn preserves_render_images_default_terminal_side_cursor_movement() {
    let (mut images, host) = kitty_images(10.0, 10.0);
    let result = images
        .render_image(&host, "AAAA", dims(20.0, 20.0), &max_width(2.0))
        .expect("kitty image");
    assert!(!result.sequence.contains(",C=1,"));
    assert_eq!(result.rows, 2.0);
}

#[test]
fn can_opt_render_image_into_no_terminal_side_cursor_movement() {
    let (mut images, host) = kitty_images(10.0, 10.0);
    let options = ImageRenderOptions {
        move_cursor: Some(false),
        ..max_width(2.0)
    };
    let result = images
        .render_image(&host, "AAAA", dims(20.0, 20.0), &options)
        .expect("kitty image");
    assert!(result.sequence.contains(",C=1,"));
    assert_eq!(result.rows, 2.0);
}

#[test]
fn registers_metadata_and_crops_a_partially_visible_placement() {
    let (mut images, host) = kitty_images(10.0, 10.0);
    let options = ImageRenderOptions {
        image_id: Some(42),
        move_cursor: Some(false),
        ..max_width(3.0)
    };
    let result = images
        .render_image(&host, "AAAA", dims(100.0, 100.0), &options)
        .expect("kitty image");
    assert_eq!(
        images.get_kitty_image_metadata(&result.sequence),
        Some(KittyImageMetadata {
            image_id: 42,
            columns: 3.0,
            rows: 3.0,
            width_px: 100.0,
            height_px: 100.0,
        })
    );
    assert!(
        images
            .crop_kitty_image_line(&result.sequence, 2.0, 1.0)
            .contains("y=66,h=34,r=1")
    );
}

#[test]
fn creates_placement_only_commands_for_uploaded_and_cropped_images() {
    let mut images = TerminalImages::new();
    images.register_kitty_image_metadata(KittyImageMetadata {
        image_id: 42,
        columns: 3.0,
        rows: 3.0,
        width_px: 100.0,
        height_px: 100.0,
    });
    let transmission = encode_kitty(
        &"A".repeat(8192),
        &KittyEncodeOptions {
            columns: Some(3.0),
            rows: Some(3.0),
            image_id: Some(42),
            move_cursor: Some(false),
        },
    );
    let line = format!(
        "left {} right",
        images.crop_kitty_image_line(&transmission, 2.0, 1.0)
    );
    let placement = images.get_kitty_image_placement(&line).expect("placement");
    assert_eq!(images.get_kitty_image_placement_rows(&line), Some(1.0));
    assert_eq!(
        placement.transmission_bytes,
        (line.len() - "left ".len() - " right".len()) as f64
    );
    assert_eq!(placement.estimated_decoded_bytes, 100.0 * 100.0 * 4.0);
    assert_eq!(placement.rows, 1.0);
    assert_eq!(
        placement.sequence,
        "\x1b_Ga=p,q=2,C=1,c=3,i=42,y=66,h=34,r=1\x1b\\"
    );
    assert_eq!(
        placement.replacement_line,
        format!("left {} right", placement.sequence)
    );
    assert!(!placement.replacement_line.contains("AAAA"));
}

#[test]
fn honors_max_height_cells_by_reducing_rendered_width() {
    let (mut images, host) = kitty_images(10.0, 10.0);
    let options = ImageRenderOptions {
        max_height_cells: Some(5.0),
        ..max_width(10.0)
    };
    let result = images
        .render_image(&host, "AAAA", dims(10.0, 100.0), &options)
        .expect("kitty image");
    assert_eq!(result.rows, 5.0);
    assert!(result.sequence.contains(",c=1,r=5"));
}

#[test]
fn reserves_at_least_one_kitty_row_for_thin_images() {
    let (mut images, host) = kitty_images(9.0, 18.0);
    let result = images
        .render_image(&host, "AAAA", dims(1200.0, 12.0), &max_width(60.0))
        .expect("kitty image");
    assert_eq!(result.rows, 1.0);
    assert!(result.sequence.contains(",c=60,r=1;"));
}

#[test]
fn keeps_the_ceiling_placement_when_rounding_down_would_increase_distortion() {
    let (mut images, host) = kitty_images(15.0, 28.0);
    let result = images
        .render_image(&host, "AAAA", dims(615.0, 86.0), &max_width(60.0))
        .expect("kitty image");
    assert_eq!(result.rows, 5.0);
    assert!(result.sequence.contains(",c=60,r=5;"));
}

#[test]
fn chooses_thin_kitty_widths_by_proportions_while_keeping_at_least_one_column() {
    let (mut images, host) = kitty_images(1.0, 1.0);
    for (width_px, columns) in [(1.0, 1.0), (140.0, 1.0), (149.0, 2.0)] {
        let options = ImageRenderOptions {
            max_height_cells: Some(10.0),
            ..max_width(30.0)
        };
        let result = images
            .render_image(&host, "AAAA", dims(width_px, 1000.0), &options)
            .expect("kitty image");
        assert_eq!(result.columns, columns);
        assert_eq!(result.rows, 10.0);
        assert!(result.sequence.contains(&format!(",c={columns},r=10;")));
    }
}

#[test]
fn keeps_iterm2s_ceiling_width_when_height_limited() {
    let mut images = TerminalImages::new();
    images.set_capabilities(expected(Some(ImageProtocol::Iterm2), true, true));
    images.set_cell_dimensions(CellDimensions {
        width_px: 14.0,
        height_px: 28.0,
    });
    let options = ImageRenderOptions {
        max_height_cells: Some(15.0),
        ..max_width(30.0)
    };
    let result = images
        .render_image(&FakeHost::new(), "AAAA", dims(400.0, 900.0), &options)
        .expect("iterm2 image");
    assert_eq!(result.columns, 14.0);
    assert_eq!(result.rows, 15.0);
    assert_eq!(
        result.sequence,
        "\x1b]1337;File=inline=1;size=3;width=14;height=auto:AAAA\x07"
    );
}

#[test]
fn renders_nothing_without_an_image_protocol() {
    let mut images = TerminalImages::new();
    images.set_capabilities(expected(None, true, true));
    assert_eq!(
        images.render_image(&FakeHost::new(), "AAAA", dims(1.0, 1.0), &max_width(2.0)),
        None
    );
}

#[test]
fn keeps_kitty_cell_size_state_per_instance() {
    let (mut first, host) = kitty_images(10.0, 10.0);
    let (mut second, _) = kitty_images(20.0, 10.0);
    first.register_kitty_image_metadata(KittyImageMetadata {
        image_id: 7,
        columns: 1.0,
        rows: 9.0,
        width_px: 1.0,
        height_px: 1.0,
    });
    assert_eq!(first.get_max_kitty_image_rows(), 9.0);
    assert_eq!(second.get_max_kitty_image_rows(), 0.0);
    let a = first
        .render_image(&host, "AAAA", dims(100.0, 100.0), &max_width(4.0))
        .expect("kitty image");
    let b = second
        .render_image(&host, "AAAA", dims(100.0, 100.0), &max_width(4.0))
        .expect("kitty image");
    assert_eq!(a.rows, 4.0);
    assert_eq!(b.rows, 8.0);
}

#[test]
fn reads_the_extent_of_kitty_and_iterm2_lines() {
    let (mut images, host) = kitty_images(10.0, 10.0);
    let options = ImageRenderOptions {
        image_id: Some(9),
        ..max_width(3.0)
    };
    let result = images
        .render_image(&host, "AAAA", dims(100.0, 100.0), &options)
        .expect("kitty image");
    let line = format!("ab{}", result.sequence);
    assert_eq!(
        images.get_image_line_extent(&line),
        Some(ImageLineExtent {
            first_row: 0.0,
            last_row: 2.0,
            start_col: 2.0,
            end_col: 5.0,
        })
    );
    let iterm2 = "xy\x1b[4A\x1b]1337;File=inline=1;size=3;width=60;height=auto:AAAA\x07";
    assert_eq!(
        images.get_image_line_extent(iterm2),
        Some(ImageLineExtent {
            first_row: -4.0,
            last_row: 0.0,
            start_col: 2.0,
            end_col: 62.0,
        })
    );
    let auto_width = "\x1b]1337;File=inline=1;width=auto:AAAA\x07";
    assert_eq!(
        images
            .get_image_line_extent(auto_width)
            .map(|extent| extent.end_col),
        Some(f64::INFINITY)
    );
    assert_eq!(images.get_image_line_extent("plain text"), None);
}

#[test]
fn strips_kitty_and_iterm2_sequences_keeping_text() {
    let line = "a\x1b_Ga=T;AAAA\x1b\\b\x1b[3A\x1b]1337;File=inline=1:AAAA\x07c";
    assert_eq!(strip_image_sequences(line), "abc");
}

#[test]
fn reads_png_dimensions_from_the_ihdr_chunk() {
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAADCAYAAA==";
    assert_eq!(get_png_dimensions(png), Some(dims(2.0, 3.0)));
    assert_eq!(get_png_dimensions("AAAA"), None);
}

fn fallback(
    caps: TerminalCapabilities,
    dimensions: ImageDimensions,
    filename: Option<&str>,
) -> String {
    let mut images = TerminalImages::new();
    images.set_capabilities(caps);
    images.image_fallback(&FakeHost::new(), "image/png", Some(dimensions), filename)
}

#[test]
fn shortens_home_prefixed_absolute_paths_without_hyperlinks() {
    let result = fallback(
        expected(None, false, false),
        dims(1280.0, 720.0),
        Some("/home/tester/.pi/agent/shot.png"),
    );
    assert_eq!(result, "[Image: ~/.pi/agent/shot.png [image/png] 1280x720]");
}

#[test]
fn wraps_shortened_absolute_paths_in_osc_8_file_links_when_hyperlinks_are_enabled() {
    let abs = "/home/tester/.pi/agent/shot.png";
    let result = fallback(expected(None, false, true), dims(10.0, 10.0), Some(abs));
    assert!(result.contains("\x1b]8;;file://"));
    assert!(result.contains(abs));
    let visible = result
        .replace("\x1b]8;;file:///home/tester/.pi/agent/shot.png\x1b\\", "")
        .replace("\x1b]8;;\x1b\\", "");
    assert_eq!(visible, "[Image: ~/.pi/agent/shot.png [image/png] 10x10]");
}

#[test]
fn leaves_bare_basenames_unchanged_and_does_not_hyperlink_them() {
    let result = fallback(
        expected(None, false, true),
        dims(1.0, 1.0),
        Some("clankolas.png"),
    );
    assert_eq!(result, "[Image: clankolas.png [image/png] 1x1]");
    assert!(!result.contains("\x1b]8;"));
}

#[test]
fn omits_filename_segment_when_not_provided() {
    assert_eq!(
        fallback(expected(None, false, false), dims(8.0, 6.0), None),
        "[Image: [image/png] 8x6]"
    );
}

#[test]
fn builds_file_urls_like_path_to_file_url() {
    assert_eq!(
        path_to_file_url(Platform::Linux, "/a/b^c{d}|e[f]`g h\"i<j>k#l?m%n\\o\u{e9}~"),
        "file:///a/b%5Ec%7Bd%7D%7Ce%5Bf%5D%60g%20h%22i%3Cj%3Ek%23l%3Fm%25n%5Co%C3%A9%7E"
    );
    assert_eq!(
        path_to_file_url(Platform::Linux, "/a/../b//c/"),
        "file:///b/c/"
    );
    assert_eq!(path_to_file_url(Platform::Linux, "/"), "file:///");
    assert_eq!(
        path_to_file_url(Platform::Win32, "C:\\Users\\me\\a b.png"),
        "file:///C:/Users/me/a%20b.png"
    );
}

#[test]
fn wraps_text_in_osc_8_open_and_close_sequences() {
    assert_eq!(
        hyperlink("click me", "https://example.com"),
        "\x1b]8;;https://example.com\x1b\\click me\x1b]8;;\x1b\\"
    );
}

#[test]
fn preserves_ansi_styling_inside_the_hyperlink() {
    let styled = "\x1b[4m\x1b[34mclick me\x1b[0m";
    let result = hyperlink(styled, "https://example.com");
    assert!(result.starts_with("\x1b]8;;https://example.com\x1b\\"));
    assert!(result.contains(styled));
    assert!(result.ends_with("\x1b]8;;\x1b\\"));
}

#[test]
fn works_with_empty_text() {
    assert_eq!(
        hyperlink("", "https://example.com"),
        "\x1b]8;;https://example.com\x1b\\\x1b]8;;\x1b\\"
    );
}

#[test]
fn works_with_file_uris() {
    let result = hyperlink("README.md", "file:///home/user/README.md");
    assert!(result.contains("file:///home/user/README.md"));
    assert!(result.contains("README.md"));
}

#[test]
fn leaves_text_unlinked_when_the_url_is_too_long() {
    let url = format!("https://example.com/{}", "a".repeat(8192));
    assert_eq!(hyperlink("text", &url), "text");
}
