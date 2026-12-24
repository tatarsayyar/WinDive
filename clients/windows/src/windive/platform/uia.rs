//! IDs defined by the Windows UI Automation control type contract.
pub mod control {
    use windows::Win32::UI::Accessibility::*;
    pub const BUTTON: i32 = UIA_ButtonControlTypeId.0;
    pub const CHECK_BOX: i32 = UIA_CheckBoxControlTypeId.0;
    pub const COMBO_BOX: i32 = UIA_ComboBoxControlTypeId.0;
    pub const EDIT: i32 = UIA_EditControlTypeId.0;
    pub const HYPERLINK: i32 = UIA_HyperlinkControlTypeId.0;
    pub const IMAGE: i32 = UIA_ImageControlTypeId.0;
    pub const LIST_ITEM: i32 = UIA_ListItemControlTypeId.0;
    pub const MENU_ITEM: i32 = UIA_MenuItemControlTypeId.0;
    pub const RADIO_BUTTON: i32 = UIA_RadioButtonControlTypeId.0;
    pub const TAB_ITEM: i32 = UIA_TabItemControlTypeId.0;
    pub const TEXT: i32 = UIA_TextControlTypeId.0;
    pub const TREE_ITEM: i32 = UIA_TreeItemControlTypeId.0;
    pub const GROUP: i32 = UIA_GroupControlTypeId.0;
    pub const DATA_ITEM: i32 = UIA_DataItemControlTypeId.0;
    pub const DOCUMENT: i32 = UIA_DocumentControlTypeId.0;
    pub const SLIDER: i32 = UIA_SliderControlTypeId.0;
    pub const SPINNER: i32 = UIA_SpinnerControlTypeId.0;
    pub const WINDOW: i32 = UIA_WindowControlTypeId.0;
    pub const SPLIT_BUTTON: i32 = UIA_SplitButtonControlTypeId.0;
}
pub fn role(kind: i32) -> &'static str {
    use control::*;
    match kind {
        BUTTON | SPLIT_BUTTON => "button",
        CHECK_BOX => "checkbox",
        COMBO_BOX => "combobox",
        EDIT => "edit",
        TEXT => "text",
        HYPERLINK => "link",
        IMAGE => "image",
        LIST_ITEM => "listitem",
        MENU_ITEM => "menuitem",
        RADIO_BUTTON => "radio",
        TAB_ITEM => "tab",
        TREE_ITEM => "treeitem",
        DATA_ITEM => "item",
        DOCUMENT => "document",
        SLIDER => "slider",
        SPINNER => "spinner",
        WINDOW => "window",
        _ => "group",
    }
}
