//! WinDive desktop primitives. Only foreground operations are supported.
pub mod frame;
pub mod keys;
pub mod uia;
pub mod win;
pub mod lines {
    #[derive(Debug, PartialEq, Eq, Clone, Copy)]
    pub enum Button {
        Left,
        Right,
    }
}
pub mod protocol {

    #[derive(Clone, Debug)]
    pub struct DisplayInfo {
        pub id: u32,
        pub origin: [f64; 2],
        pub width_pt: f64,
        pub height_pt: f64,
    }
}
pub mod plan {
    use super::lines::Button;
    #[derive(Debug, PartialEq, Clone)]
    pub enum PlannedEvent {
        Unicode { text: String },
        KeyDown { key: String },
        KeyUp { key: String },
        MouseMove { x: f64, y: f64 },
        MouseDown { button: Button },
        MouseUp { button: Button },
        Scroll { dx: i64, dy: i64 },
    }
}
pub mod backend {
    use super::plan::PlannedEvent;
    #[derive(Clone, Debug)]
    pub struct Frame {
        pub width: u32,
        pub height: u32,
        pub jpeg: Vec<u8>,
    }
    pub trait Input {
        fn post(&mut self, batch: &[PlannedEvent]) -> Result<(), String>;
        fn open_app(&self, name: &str) -> Result<String, String>;
        fn release_all(&mut self) -> Result<(), String> {
            Ok(())
        }
    }
}
