//! SSD1680 command bytes and the fixed data bytes the drivers send with them,
//! named after the datasheet's command table.

/// Driver Output Control: MUX (gate lines − 1) and gate scan order.
pub(crate) const DRIVER_OUTPUT_CONTROL: u8 = 0x01;
/// Gate Driving Voltage Control (VGH).
pub(crate) const GATE_DRIVING_VOLTAGE: u8 = 0x03;
/// Source Driving Voltage Control (VSH1, VSH2, VSL).
pub(crate) const SOURCE_DRIVING_VOLTAGE: u8 = 0x04;
/// Deep Sleep Mode.
pub(crate) const DEEP_SLEEP_MODE: u8 = 0x10;
/// Data Entry Mode Setting (RAM address counter direction).
pub(crate) const DATA_ENTRY_MODE_SETTING: u8 = 0x11;
/// Software reset.
pub(crate) const SW_RESET: u8 = 0x12;
/// Temperature Sensor Control (internal or external sensor).
pub(crate) const TEMP_SENSOR_CONTROL: u8 = 0x18;
/// Master Activation: run the display update sequence set by 0x22.
pub(crate) const MASTER_ACTIVATION: u8 = 0x20;
/// Display Update Control 1 (RAM content options, source output mode).
pub(crate) const DISPLAY_UPDATE_CONTROL_1: u8 = 0x21;
/// Display Update Control 2 (the update sequence 0x20 runs).
pub(crate) const DISPLAY_UPDATE_CONTROL_2: u8 = 0x22;
/// Write RAM (black/white), the "new image" plane.
pub(crate) const WRITE_RAM_BW: u8 = 0x24;
/// Write RAM (red), the "previous image" plane on B/W panels.
pub(crate) const WRITE_RAM_RED: u8 = 0x26;
/// VCOM Sense: enter VCOM sensing and hold for the 0x29 duration.
pub(crate) const VCOM_SENSE: u8 = 0x28;
/// VCOM Sense Duration.
pub(crate) const VCOM_SENSE_DURATION: u8 = 0x29;
/// Write Register for VCOM Control.
pub(crate) const WRITE_VCOM_CONTROL: u8 = 0x2B;
/// Write VCOM register.
pub(crate) const WRITE_VCOM_REGISTER: u8 = 0x2C;
/// Write LUT register (153 bytes of waveform data).
pub(crate) const WRITE_LUT: u8 = 0x32;
/// Border Waveform Control.
pub(crate) const BORDER_WAVEFORM_CONTROL: u8 = 0x3C;
/// End Option (EOPT).
pub(crate) const END_OPTION: u8 = 0x3F;
/// Set RAM X address start/end (in bytes).
pub(crate) const SET_RAM_X_WINDOW: u8 = 0x44;
/// Set RAM Y address start/end (in gate lines).
pub(crate) const SET_RAM_Y_WINDOW: u8 = 0x45;
/// Set RAM X address counter.
pub(crate) const SET_RAM_X_COUNTER: u8 = 0x4E;
/// Set RAM Y address counter.
pub(crate) const SET_RAM_Y_COUNTER: u8 = 0x4F;

/// 0x18 data: use the internal temperature sensor.
pub(crate) const TEMP_SENSOR_INTERNAL: u8 = 0x80;
/// 0x10 data: deep sleep mode 1, which keeps both RAM planes.
pub(crate) const DEEP_SLEEP_MODE_1: u8 = 0x01;

/// 0x22 data: full refresh with the OTP waveform (load temperature, load LUT,
/// display, power off).
pub(crate) const UPDATE_SEQ_FULL: u8 = 0xF7;
/// 0x22 data: fast (differential) refresh with the OTP waveform.
pub(crate) const UPDATE_SEQ_FAST: u8 = 0xFF;
/// 0x22 data: refresh with the LUT already in the register (no LUT load).
pub(crate) const UPDATE_SEQ_CUSTOM: u8 = 0xCF;

/// Length of the waveform part of a 159-byte custom LUT, sent with 0x32.
pub(crate) const LUT_WAVEFORM_LEN: usize = 153;
/// Index of the 0x3F (End Option) byte in a custom LUT.
pub(crate) const LUT_END_OPTION: usize = 153;
/// Index of the 0x03 (gate voltage) byte in a custom LUT.
pub(crate) const LUT_GATE_VOLTAGE: usize = 154;
/// Index of the first of the three 0x04 (source voltage) bytes in a custom LUT.
pub(crate) const LUT_SOURCE_VOLTAGE: usize = 155;
/// Index of the 0x2C (VCOM) byte in a custom LUT.
pub(crate) const LUT_VCOM: usize = 158;
