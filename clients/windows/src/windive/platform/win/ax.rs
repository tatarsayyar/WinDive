//! WinDive UIA automation. Bound latency and request only metadata needed by the live tree.
use super::probe;
use crate::platform::uia;
use windows::{
    Win32::{System::Com::*, UI::Accessibility::*},
    core::Interface,
};
fn err(site: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("UIA {site}: 0x{:08X}", e.code().0)
}
struct WinAx {
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    store: Vec<IUIAutomationElement>,
}
impl WinAx {
    fn connect() -> windows::core::Result<Self> {
        unsafe {
            let host: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            host.SetTransactionTimeout(600)?;
            host.SetConnectionTimeout(350)?;
            let uia = host.cast::<IUIAutomation>()?;
            let cache = uia.CreateCacheRequest()?;
            cache.SetTreeScope(TreeScope_Subtree)?;
            cache.SetTreeFilter(&uia.ControlViewCondition()?)?;
            for prop in [
                UIA_IsPasswordPropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_NamePropertyId,
                UIA_IsEnabledPropertyId,
                UIA_ControlTypePropertyId,
                UIA_AutomationIdPropertyId,
            ] {
                cache.AddProperty(prop)?;
            }
            Ok(Self {
                uia,
                cache,
                store: Vec::new(),
            })
        }
    }
}
mod live;
pub use live::{DataRole, LiveAction, LiveControl, LiveTree};
