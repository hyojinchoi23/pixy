use crate::components::select_list::SelectListTheme;
use crate::editor_component::BorderColor;

#[derive(Clone)]
pub struct EditorTheme {
    pub border_color: BorderColor,
    pub select_list: SelectListTheme,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct EditorOptions {
    pub padding_x: Option<f64>,
    pub autocomplete_max_visible: Option<f64>,
}
