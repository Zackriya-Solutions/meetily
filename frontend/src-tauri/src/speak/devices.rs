// speak/devices.rs
//
// Device listing for "speak translated" and loopback rejection.

use cpal::traits::{DeviceTrait, HostTrait};
use serde::Serialize;

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpeakDevices {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    /// First BlackHole device found among the outputs (virtual cable to the meeting app).
    pub blackhole: Option<String>,
}

fn is_blackhole(name: &str) -> bool {
    name.to_lowercase().contains("blackhole")
}

/// True when `name` must not be used as the speak microphone: any BlackHole device
/// (it would feed the spoken translation back in) or the selected output device itself.
pub fn is_loopback_input(name: &str, output: Option<&str>) -> bool {
    is_blackhole(name) || output.is_some_and(|o| o == name)
}

/// Pure part of the listing, testable without hardware.
pub fn build_devices(inputs: Vec<String>, outputs: Vec<String>) -> SpeakDevices {
    let blackhole = outputs.iter().find(|n| is_blackhole(n)).cloned();
    SpeakDevices { inputs, outputs, blackhole }
}

/// Names of the system's input and output devices, via cpal.
pub fn list() -> SpeakDevices {
    let host = cpal::default_host();
    let names = |devs: Result<Vec<cpal::Device>, _>| -> Vec<String> {
        devs.map(|d| d.into_iter().filter_map(|d| d.name().ok()).collect()).unwrap_or_default()
    };
    let inputs = names(host.input_devices().map(|i| i.collect()));
    let outputs = names(host.output_devices().map(|i| i.collect()));
    build_devices(inputs, outputs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_loopback_input() {
        assert!(is_loopback_input("BlackHole 2ch", None));
        assert!(is_loopback_input("blackhole 16ch", Some("MacBook Speakers")));
        assert!(is_loopback_input("BlackHole 2ch", Some("BlackHole 2ch")));
        assert!(is_loopback_input("External Mic", Some("External Mic")));
        assert!(!is_loopback_input("MacBook Pro Microphone", None));
        assert!(!is_loopback_input("MacBook Pro Microphone", Some("BlackHole 2ch")));
    }

    #[test]
    fn blackhole_detected_from_names() {
        let outs = vec!["MacBook Pro Speakers".to_string(), "BlackHole 2ch".to_string()];
        let ins = vec!["MacBook Pro Microphone".to_string()];
        let d = build_devices(ins.clone(), outs.clone());
        assert_eq!(d.blackhole.as_deref(), Some("BlackHole 2ch"));
        assert_eq!(d.inputs, ins);
        assert_eq!(d.outputs, outs);
        let none = build_devices(ins, vec!["Speakers".into()]);
        assert_eq!(none.blackhole, None);
    }
}
