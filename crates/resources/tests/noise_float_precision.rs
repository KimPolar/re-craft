//! The installed Java 26.3 codec reads noise amplitudes as correctly rounded doubles.
use native_resources::noise::decode_normal_noise;

#[test]
fn normal_noise_decimals_match_java_double_bits() {
    // These literals occur in the 26.3 ridge, offset, nether temperature and
    // jagged noise definitions. Their bit patterns were obtained with Java 25
    // Double.parseDouble, rather than by parsing the JSON with serde_json.
    for (literal, expected) in [
        ("0.9147152149950137", 0x3fed4558d7b1d486),
        ("0.9381732587751005", 0x3fee0583ed0d7735),
        ("0.9494731054427981", 0x3fee62156c09de3a),
        ("1.0383104856073737", 0x3ff09ceb74ac70d7),
    ] {
        let document = format!(r#"{{"base_amplitude":{literal},"base_octave":-7}}"#);
        let noise = decode_normal_noise(document.as_bytes()).unwrap();
        assert_eq!(noise.base_amplitude.to_bits(), expected, "noise: {literal}");

        // Other data-pack paths deserialize into Value before interpreting
        // their numeric fields, so exercise that path as well.
        let value: serde_json::Value = serde_json::from_str(literal).unwrap();
        assert_eq!(
            value.as_f64().unwrap().to_bits(),
            expected,
            "value: {literal}"
        );
    }
}
