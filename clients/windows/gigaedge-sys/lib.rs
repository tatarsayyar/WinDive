//! Raw bindings for the WinDive GigaEdge bridge.
type P = *mut std::ffi::c_void;

unsafe extern "C" {
    pub fn wd_edge_voice_new(root: *const u16, names: *const u8, length: usize, api: *const P, env: P) -> P;
    pub fn wd_edge_voice_free(voice: P);
    pub fn wd_edge_voice_speak(
        voice: P,
        text: *const u8,
        length: usize,
        speaker: i32,
        emit: unsafe extern "C" fn(P, *const i16, usize) -> i32,
        ctx: P,
    ) -> i32;
}
