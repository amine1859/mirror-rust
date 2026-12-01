use mirror_rust_lib::devices::{model_from_info, parse_devices};

#[test]
fn parses_a_usb_device() {
    let output = "List of devices attached\nR58M12ABCDE\tdevice product:beyond1lte model:SM_G973F device:beyond1 transport_id:1\n";
    let devices = parse_devices(output);
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].serial, "R58M12ABCDE");
    assert_eq!(devices[0].state, "device");
    assert_eq!(devices[0].model, "SM G973F");
    assert_eq!(devices[0].port, "", "USB devices have no port");
}

#[test]
fn splits_a_wireless_address_into_ip_and_port() {
    let output =
        "List of devices attached\n192.168.1.42:5555\tdevice model:Pixel_8 transport_id:3\n";
    let devices = parse_devices(output);
    assert_eq!(devices[0].ip, "192.168.1.42");
    assert_eq!(devices[0].port, "5555");
    assert_eq!(devices[0].model, "Pixel 8");
}

#[test]
fn keeps_unauthorised_devices_visible() {
    let output = "List of devices attached\nABCD1234\tunauthorized usb:1-1 transport_id:4\n";
    let devices = parse_devices(output);
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].state, "unauthorized");
}

#[test]
fn ignores_the_header_and_daemon_notices() {
    let output = "* daemon not running; starting now at tcp:5037\n* daemon started successfully\nList of devices attached\n\n";
    assert!(parse_devices(output).is_empty());
}

#[test]
fn handles_an_empty_device_list() {
    assert!(parse_devices("List of devices attached\n\n").is_empty());
}

#[test]
fn extracts_the_model_from_an_info_string() {
    assert_eq!(
        model_from_info("product:x model:SM_M325F transport_id:2"),
        "SM M325F"
    );
    assert_eq!(model_from_info("product:x transport_id:2"), "");
}

#[test]
fn parses_mdns_address_instead_of_service_name() {
    let output = "List of discovered mdns services\nadb-Pixel-abc _adb-tls-connect._tcp 192.168.1.42:37123\n";
    let devices = mirror_rust_lib::devices::parse_mdns_services(output);
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].serial, "192.168.1.42:37123");
    assert_eq!(devices[0].ip, "192.168.1.42");
    assert_eq!(devices[0].port, "37123");
}

#[test]
fn phone_controls_only_allow_known_keys() {
    use mirror_rust_lib::actions::control_key;
    assert_eq!(control_key("home"), Some("KEYCODE_HOME"));
    assert_eq!(control_key("volume-up"), Some("KEYCODE_VOLUME_UP"));
    assert_eq!(control_key("unexpected"), None);
}

#[test]
fn stream_presets_offer_smooth_and_bandwidth_modes() {
    use mirror_rust_lib::scrcpy::preset_flags;
    assert!(preset_flags("Medium").contains(&"60".to_string()));
    assert!(preset_flags("Low").contains(&"30".to_string()));
}

#[test]
fn watch_mode_uses_fullscreen_and_does_not_lock_rotation() {
    let args = mirror_rust_lib::scrcpy::watch_flags(false);
    assert!(args.contains(&"--fullscreen".to_string()));
    assert!(args.contains(&"--disable-screensaver".to_string()));
    assert!(args.contains(&"1080".to_string()));
    assert!(args.contains(&"60".to_string()));
    assert!(!args
        .iter()
        .any(|arg| arg.contains("orientation") || arg == "--no-audio"));
}
