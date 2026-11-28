use crate::session::{validate_value, Size};

pub struct ClientSettings {
    pub width: u16,
    pub height: u16,
    pub bpp: u16,
    pub keyboard_layout: u32,
    pub connection_type: u8,
    pub hostname: String,
    pub performance_flags: u32,
}

impl Default for ClientSettings {
    fn default() -> Self {
        Self {
            width: 1024,
            height: 768,
            bpp: 16,
            keyboard_layout: 0x0000_0409,
            connection_type: 0,
            hostname: "RemoteAppClient".to_owned(),
            performance_flags: 0x0000_0007,
        }
    }
}

impl ClientSettings {
    pub fn session_record(&self) -> String {
        format!(
            "v1\n{}x{}\n{}\n{}\n{}\n{}\n{}",
            self.width,
            self.height,
            self.bpp,
            self.keyboard_layout,
            self.connection_type,
            self.hostname,
            self.performance_flags,
        )
    }

    pub fn set_size(&mut self, value: &str) -> Result<(), String> {
        let size: Size = value.parse()?;
        self.width = size.width;
        self.height = size.height;
        Ok(())
    }

    pub fn set_bpp(&mut self, value: &str) -> Result<(), String> {
        self.bpp = match value {
            "8" => 8,
            "15" => 15,
            "16" => 16,
            "24" => 24,
            "32" => 32,
            _ => return Err("--bpp requires 8, 15, 16, 24, or 32".to_owned()),
        };
        Ok(())
    }

    pub fn set_keyboard(&mut self, value: &str) -> Result<(), String> {
        self.keyboard_layout = match value.to_ascii_lowercase().as_str() {
            "us" => 0x0409,
            "uk" => 0x0809,
            "de" => 0x0407,
            "fr" => 0x040c,
            "ja" => 0x0411,
            "zh-cn" => 0x0804,
            "ru" => 0x0419,
            value => {
                let number = match value.strip_prefix("0x") {
                    Some(hex) => u32::from_str_radix(hex, 16),
                    None => value.parse(),
                };
                number
                    .ok()
                    .filter(|number| *number != 0)
                    .ok_or("--kbd requires a layout name or a nonzero Windows layout ID")?
            }
        };
        Ok(())
    }

    pub fn set_network(&mut self, value: &str) -> Result<(), String> {
        self.connection_type = match value {
            "modem" | "1" => 1,
            "broadband-low" | "2" => 2,
            "satellite" | "3" => 3,
            "broadband-high" | "broadband" | "4" => 4,
            "wan" | "5" => 5,
            "lan" | "6" => 6,
            _ => return Err(
                "--network requires modem, broadband-low, satellite, broadband-high, wan, or lan"
                    .to_owned(),
            ),
        };
        Ok(())
    }

    pub fn set_hostname(&mut self, value: String) -> Result<(), String> {
        validate_value("client hostname", &value)?;
        if value.trim().is_empty() || value.encode_utf16().count() > 15 {
            return Err("--client-hostname requires 1 to 15 UTF-16 code units".to_owned());
        }
        self.hostname = value;
        Ok(())
    }

    pub fn set_performance(&mut self, value: &str) -> Result<(), String> {
        self.performance_flags = match value {
            "balanced" => 0x07,
            "low-bandwidth" => 0x0f,
            "compatibility" => 0,
            _ => {
                return Err(
                    "--performance requires balanced, low-bandwidth, or compatibility".to_owned(),
                )
            }
        };
        Ok(())
    }

    pub fn toggle(&mut self, option: &str, value: &str) -> Result<(), String> {
        let enabled = match value {
            "on" => true,
            "off" => false,
            _ => return Err(format!("{} requires on or off", option)),
        };
        let (bit, bit_means_enabled) = match option {
            "--wallpaper" => (0x01, false),
            "--full-window-drag" => (0x02, false),
            "--menu-animation" => (0x04, false),
            "--themes" => (0x08, false),
            "--font-smoothing" => (0x80, true),
            _ => return Err(format!("unknown performance option {}", option)),
        };
        if enabled == bit_means_enabled {
            self.performance_flags |= bit;
        } else {
            self.performance_flags &= !bit;
        }
        Ok(())
    }
}
