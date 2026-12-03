use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pixy_tui::native_modifiers::is_native_modifier_pressed;
use pixy_tui::native_platform::{
    ClipboardRead, ModifierKey, NativeClipboard, NativePlatformHelper, NativePlatformHelpers,
    Platform, native_helper_path,
};

struct MockHelper {
    available: Cell<bool>,
    text_calls: Cell<usize>,
    modifier: Option<bool>,
}

impl MockHelper {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            available: Cell::new(false),
            text_calls: Cell::new(0),
            modifier: None,
        })
    }
}

impl NativeClipboard for MockHelper {
    fn get_text(&self) -> Result<ClipboardRead<String>, String> {
        self.text_calls.set(self.text_calls.get() + 1);
        Ok(if self.available.get() {
            ClipboardRead::Value("X11".into())
        } else {
            ClipboardRead::Unavailable
        })
    }

    fn get_image(&self) -> Result<ClipboardRead<Vec<u8>>, String> {
        Ok(ClipboardRead::Empty)
    }
}

impl NativePlatformHelper for MockHelper {
    fn is_modifier_pressed(&self, _key: ModifierKey) -> Option<bool> {
        self.modifier
    }
}

fn candidates(native_path: &str) -> Vec<String> {
    vec![format!("/virtual/{native_path}")]
}

#[test]
fn linux_loads_x11_lazily_and_rechecks_display() {
    let helper = MockHelper::new();
    let loaded: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let mut loader = |module_path: &str| {
        loaded.borrow_mut().push(module_path.to_string());
        Some(helper.clone() as Rc<dyn NativePlatformHelper>)
    };
    let mut helpers = NativePlatformHelpers::new();
    let mut clipboard = |helpers: &mut NativePlatformHelpers, display: Option<&str>| {
        helpers.get_native_clipboard(Platform::Linux, "arm64", display, &candidates, &mut loader)
    };

    assert!(clipboard(&mut helpers, None).is_none());
    assert!(loaded.borrow().is_empty());

    let first = clipboard(&mut helpers, Some(":0")).unwrap();
    assert_eq!(
        loaded.borrow().as_slice(),
        [candidates(&native_helper_path("linux", "arm64", "-x11").unwrap())[0].clone()]
    );
    assert_eq!(helper.text_calls.get(), 0);
    assert_eq!(first.get_text(), Ok(ClipboardRead::Unavailable));
    helper.available.set(true);
    assert_eq!(first.get_text(), Ok(ClipboardRead::Value("X11".into())));
    assert_eq!(first.get_image(), Ok(ClipboardRead::Empty));

    assert!(clipboard(&mut helpers, None).is_none());
    let again = clipboard(&mut helpers, Some(":1")).unwrap();
    assert!(Rc::ptr_eq(&first, &again));
    assert_eq!(loaded.borrow().len(), 1);
}

#[test]
fn caches_failed_loads_and_skips_unsupported_architectures() {
    let attempts = Cell::new(0);
    let mut loader = |_: &str| {
        attempts.set(attempts.get() + 1);
        None
    };
    let mut helpers = NativePlatformHelpers::new();
    for _ in 0..2 {
        assert!(
            helpers
                .get_native_platform_helper(Platform::Darwin, "arm64", &candidates, &mut loader)
                .is_none()
        );
    }
    assert_eq!(attempts.get(), 1);
    assert!(
        helpers
            .get_native_platform_helper(Platform::Darwin, "ia32", &candidates, &mut loader)
            .is_none()
    );
    assert!(
        helpers
            .get_native_platform_helper(Platform::Linux, "arm64", &candidates, &mut loader)
            .is_none()
    );
    assert_eq!(attempts.get(), 1);
}

#[test]
fn darwin_and_win32_use_the_platform_helper_directly_as_the_clipboard() {
    let helper = MockHelper::new();
    let mut loader = |_: &str| Some(helper.clone() as Rc<dyn NativePlatformHelper>);
    let mut helpers = NativePlatformHelpers::new();
    for platform in [Platform::Darwin, Platform::Win32] {
        let clipboard = helpers
            .get_native_clipboard(platform, "x64", None, &candidates, &mut loader)
            .unwrap();
        let platform_helper = helpers
            .get_native_platform_helper(platform, "x64", &candidates, &mut loader)
            .unwrap();
        assert!(Rc::ptr_eq(&clipboard, &platform_helper));
    }
}

#[test]
fn builds_the_prebuild_path_for_supported_architectures_only() {
    let expected = [
        "native",
        "linux",
        "prebuilds",
        "linux-x64",
        "linux-platform-x11.node",
    ]
    .iter()
    .collect::<std::path::PathBuf>();
    assert_eq!(
        native_helper_path("linux", "x64", "-x11"),
        Some(expected.to_string_lossy().into_owned())
    );
    assert_eq!(native_helper_path("linux", "ia32", ""), None);
}

#[test]
fn modifier_state_is_false_without_a_helper_or_support() {
    let mut pressed = MockHelper {
        available: Cell::new(false),
        text_calls: Cell::new(0),
        modifier: Some(true),
    };
    assert!(is_native_modifier_pressed(
        Some(&pressed),
        ModifierKey::Shift
    ));
    pressed.modifier = Some(false);
    assert!(!is_native_modifier_pressed(
        Some(&pressed),
        ModifierKey::Command
    ));
    pressed.modifier = None;
    assert!(!is_native_modifier_pressed(
        Some(&pressed),
        ModifierKey::Option
    ));
    assert!(!is_native_modifier_pressed(None, ModifierKey::Control));
}
