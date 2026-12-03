use std::cell::RefCell;
use std::rc::Rc;

use pixy_tui::components::image::{Image, ImageContext, ImageOptions, ImageTheme};
use pixy_tui::terminal_image::{
    CellDimensions, ImageDimensions, ImageProtocol, KittyImageMetadata, TerminalCapabilities,
    TerminalImages,
};
use pixy_tui::tui::{Component, TuiEnv};
use pixy_tui::utils::visible_width;

use crate::components_support::identity;
use crate::virtual_terminal::FakeHost;

const JPEG: &str = "anBlZw==";
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAACgAAAAK";

struct Fixture {
    context: Rc<ImageContext>,
    images: Rc<RefCell<TerminalImages>>,
}

fn fixture(protocol: Option<ImageProtocol>, hyperlinks: bool, cell: (f64, f64)) -> Fixture {
    let images = Rc::new(RefCell::new(TerminalImages::new()));
    images.borrow_mut().set_capabilities(TerminalCapabilities {
        images: protocol,
        true_color: protocol.is_some(),
        hyperlinks,
    });
    images.borrow_mut().set_cell_dimensions(CellDimensions {
        width_px: cell.0,
        height_px: cell.1,
    });
    let context = Rc::new(ImageContext::new(
        TuiEnv {
            host: Rc::new(FakeHost::new()),
            images: Rc::clone(&images),
        },
        Rc::new(|| 0.5),
    ));
    Fixture { context, images }
}

fn image(
    fixture: &Fixture,
    data: &str,
    mime_type: &str,
    options: ImageOptions,
    dimensions: Option<(f64, f64)>,
) -> Image {
    Image::new(
        Rc::clone(&fixture.context),
        data,
        mime_type,
        ImageTheme {
            fallback_color: identity(),
        },
        options,
        dimensions.map(|(width_px, height_px)| ImageDimensions {
            width_px,
            height_px,
        }),
    )
}

fn sized_options(max_width_cells: f64, image_id: Option<u64>) -> ImageOptions {
    ImageOptions {
        max_width_cells: Some(max_width_cells),
        image_id,
        ..ImageOptions::default()
    }
}

#[test]
fn caps_image_component_height_to_a_square_pixel_box_by_default() {
    let fixture = fixture(Some(ImageProtocol::Kitty), true, (10.0, 20.0));
    let mut image = image(
        &fixture,
        "AAAA",
        "image/png",
        sized_options(10.0, None),
        Some((10.0, 100.0)),
    );
    let lines = image.render(12);
    assert_eq!(lines.len(), 5);
    assert!(lines[0].contains(",c=1,r=5"));
}

#[test]
fn places_image_sequence_on_first_line_with_empty_padding_rows() {
    let fixture = fixture(Some(ImageProtocol::Kitty), true, (10.0, 10.0));
    let mut image = image(
        &fixture,
        "AAAA",
        "image/png",
        sized_options(2.0, None),
        Some((20.0, 20.0)),
    );
    let lines = image.render(4);
    let image_id = image.get_image_id().expect("kitty image id allocated");
    assert!(lines[0].starts_with("\x1b_G"));
    assert!(lines[0].contains(",C=1,"));
    assert!(lines[0].contains(&format!(",i={image_id}")));
    assert!(lines[0].ends_with("\x1b\\"));
    assert_eq!(lines[1..].to_vec(), vec![String::new()]);
}

#[test]
fn truncates_long_image_fallback_lines_to_render_width() {
    let fixture = fixture(None, false, (9.0, 18.0));
    let width = 40;
    let mut image = Image::new(
        Rc::clone(&fixture.context),
        "AAAA",
        "image/png",
        ImageTheme {
            fallback_color: Rc::new(|text| format!("\x1b[33m{text}\x1b[0m")),
        },
        ImageOptions {
            filename: Some(format!(
                "/home/tester/images/{}.png",
                "generated-image-with-a-very-long-absolute-path".repeat(4)
            )),
            ..ImageOptions::default()
        },
        Some(ImageDimensions {
            width_px: 1280.0,
            height_px: 720.0,
        }),
    );
    let lines = image.render(width);
    assert_eq!(lines.len(), 1);
    assert!(visible_width(&lines[0]) <= width as f64);
    assert!(lines[0].contains("..."));
    assert!(lines[0].contains('~'));
}

#[test]
fn keeps_kitty_placement_reserved_lines_and_cropping_metadata_consistent_across_width_changes() {
    let fixture = fixture(Some(ImageProtocol::Kitty), true, (9.0, 18.0));
    let mut image = image(
        &fixture,
        "AAAA",
        "image/png",
        sized_options(60.0, Some(8938)),
        Some((615.0, 86.0)),
    );
    let lines = image.render(62);
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[1..].to_vec(), vec![String::new(); 3]);
    assert!(lines[0].contains(",c=60,r=4,i=8938;"));
    let images = fixture.images.borrow();
    assert_eq!(
        images.get_kitty_image_metadata(&lines[0]),
        Some(KittyImageMetadata {
            image_id: 8938,
            columns: 60.0,
            rows: 4.0,
            width_px: 615.0,
            height_px: 86.0,
        })
    );
    let cropped = images.crop_kitty_image_line(&lines[0], 1.0, 2.0);
    assert_eq!(
        images
            .get_kitty_image_placement(&cropped)
            .map(|placement| placement.sequence),
        Some("\x1b_Ga=p,q=2,C=1,c=60,i=8938,y=21,h=44,r=2\x1b\\".to_string())
    );
    drop(images);

    let narrower_lines = image.render(32);
    assert_eq!(narrower_lines.len(), 2);
    assert!(narrower_lines[0].contains(",c=30,r=2,i=8938;"));
    assert_eq!(
        fixture
            .images
            .borrow()
            .get_kitty_image_metadata(&narrower_lines[0])
            .map(|metadata| metadata.rows),
        Some(2.0)
    );
}

#[test]
fn keeps_height_limited_kitty_columns_reservations_and_crop_metadata_consistent() {
    let fixture = fixture(Some(ImageProtocol::Kitty), true, (14.0, 28.0));
    let mut image = image(
        &fixture,
        "AAAA",
        "image/png",
        sized_options(30.0, Some(8938)),
        Some((400.0, 900.0)),
    );
    let lines = image.render(32);
    assert_eq!(lines.len(), 15);
    assert!(lines[0].contains(",c=13,r=15,i=8938;"));
    let images = fixture.images.borrow();
    assert_eq!(
        images.get_kitty_image_metadata(&lines[0]),
        Some(KittyImageMetadata {
            image_id: 8938,
            columns: 13.0,
            rows: 15.0,
            width_px: 400.0,
            height_px: 900.0,
        })
    );
    assert_eq!(
        images
            .get_kitty_image_placement(&images.crop_kitty_image_line(&lines[0], 1.0, 2.0))
            .map(|placement| placement.sequence),
        Some("\x1b_Ga=p,q=2,C=1,c=13,i=8938,y=60,h=120,r=2\x1b\\".to_string())
    );
    drop(images);
    let narrower_lines = image.render(22);
    assert_eq!(narrower_lines.len(), 10);
    assert!(narrower_lines[0].contains(",c=9,r=10,i=8938;"));
}

#[test]
fn keeps_iterm2s_ceiling_based_reserved_lines_and_cursor_offset() {
    let fixture = fixture(Some(ImageProtocol::Iterm2), true, (9.0, 18.0));
    let mut image = image(
        &fixture,
        "AAAA",
        "image/png",
        sized_options(60.0, None),
        Some((615.0, 86.0)),
    );
    assert_eq!(
        image.render(62).to_vec(),
        vec![
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            "\x1b[4A\x1b]1337;File=inline=1;size=3;width=60;height=auto:AAAA\x07".to_string(),
        ]
    );
}

struct Transcoding {
    fixture: Fixture,
    calls: Rc<RefCell<Vec<String>>>,
}

fn transcoding() -> Transcoding {
    Transcoding {
        fixture: fixture(Some(ImageProtocol::Kitty), true, (10.0, 10.0)),
        calls: Rc::new(RefCell::new(Vec::new())),
    }
}

impl Transcoding {
    fn use_transcoder(&self) {
        let calls = Rc::clone(&self.calls);
        self.fixture
            .context
            .set_image_transcoder(Some(Rc::new(move |data: &str, _mime: &str| {
                calls.borrow_mut().push(data.to_string());
                (data == JPEG).then(|| PNG.to_string())
            })));
    }

    fn render(&self, data: &str, mime_type: &str) -> Vec<String> {
        image(
            &self.fixture,
            data,
            mime_type,
            ImageOptions::default(),
            Some((20.0, 20.0)),
        )
        .render(20)
        .to_vec()
    }
}

#[test]
fn sends_converted_png_data_sized_from_the_png() {
    let case = transcoding();
    case.use_transcoder();
    let lines = case.render(JPEG, "image/jpeg");
    assert!(lines[0].contains("f=100") && lines[0].contains(&format!(";{PNG}\x1b\\")));
    assert_eq!(lines.len(), 5);
}

#[test]
fn renders_a_text_fallback_until_a_working_transcoder_is_registered() {
    let case = transcoding();
    let mut image = image(
        &case.fixture,
        JPEG,
        "image/jpeg",
        ImageOptions::default(),
        None,
    );
    assert!(image.render(80)[0].starts_with("[Image: [image/jpeg]"));
    case.fixture
        .context
        .set_image_transcoder(Some(Rc::new(|_: &str, _: &str| None)));
    image.invalidate();
    assert!(image.render(80)[0].starts_with("[Image: [image/jpeg]"));
    case.use_transcoder();
    image.invalidate();
    assert!(image.render(80)[0].contains("\x1b_G"));
}

#[test]
fn converts_each_image_once() {
    let case = transcoding();
    case.use_transcoder();
    let mut image = image(
        &case.fixture,
        JPEG,
        "image/jpeg",
        ImageOptions::default(),
        None,
    );
    image.render(80);
    case.render(JPEG, "image/jpeg");
    for index in 0..40 {
        case.render(&format!("other-{index}"), "image/jpeg");
    }
    image.invalidate();
    image.render(40);
    assert_eq!(
        case.calls
            .borrow()
            .iter()
            .filter(|data| *data == JPEG)
            .count(),
        1
    );
}

#[test]
fn does_not_convert_png_data_or_iterm2_output() {
    let case = transcoding();
    case.use_transcoder();
    assert!(case.render(PNG, "image/png")[0].contains(&format!(";{PNG}\x1b\\")));
    case.fixture
        .images
        .borrow_mut()
        .set_capabilities(TerminalCapabilities {
            images: Some(ImageProtocol::Iterm2),
            true_color: true,
            hyperlinks: true,
        });
    assert!(
        case.render(JPEG, "image/jpeg")
            .last()
            .is_some_and(|line| line.ends_with(&format!(":{JPEG}\x07")))
    );
    assert!(case.calls.borrow().is_empty());
}
