#![windows_subsystem = "windows"]

fn main() {}

#[cfg(test)]
mod tests {
    #[test]
    fn v5_clean_core_bootstrap() {
        assert_eq!(2 + 2, 4);
    }
}
