pub use crate::native_platform::ModifierKey;
use crate::native_platform::NativePlatformHelper;

pub fn is_native_modifier_pressed(
    helper: Option<&dyn NativePlatformHelper>,
    key: ModifierKey,
) -> bool {
    helper
        .and_then(|helper| helper.is_modifier_pressed(key))
        .unwrap_or(false)
}
