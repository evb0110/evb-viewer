use evb_ocr_inference::{
    model::{read_network, Layer, Weights, NT},
    reader::Reader,
};

// One linear neuron with one input and a bias. The matrix includes an
// empty-cell value before the actual samples, in the same precision.
fn layer(mode: u8, training: bool) -> Vec<u8> {
    let mut bytes = vec![NT::Linear as u8, u8::from(training), 0];
    for field in [0_i32, 1, 1, 2, 0] {
        bytes.extend(field.to_le_bytes());
    }
    bytes.push(mode);
    bytes.extend(1_i32.to_le_bytes());
    bytes.extend(2_i32.to_le_bytes());
    for value in [0.0_f32, -1.25, 0.125] {
        if mode & 128 == 0 {
            bytes.extend(value.to_le_bytes());
        } else {
            bytes.extend(f64::from(value).to_le_bytes());
        }
    }
    bytes
}

#[test]
fn inference_weights_preserve_precision_and_bias() {
    for mode in [0, 4, 128] {
        let data = layer(mode, false);
        let mut reader = Reader::new(&data);
        let Layer::FC {
            w: Weights::Float { rows, cols, w },
            ..
        } = read_network(&mut reader).unwrap()
        else {
            panic!("expected float weights")
        };
        assert_eq!((rows, cols), (1, 2));
        assert_eq!(w, [-1.25, 0.125]);
        assert_eq!(reader.pos, data.len());
    }
}

#[test]
fn malformed_or_unsupported_weights_are_rejected() {
    let data = layer(0, false);
    for len in 0..data.len() {
        assert!(read_network(&mut Reader::new(&data[..len])).is_err());
    }
    for invalid in [layer(0, true), layer(1, false)] {
        assert!(read_network(&mut Reader::new(&invalid)).is_err());
    }
    let mut oversized = data;
    oversized[24..28].copy_from_slice(&i32::MAX.to_le_bytes());
    assert!(read_network(&mut Reader::new(&oversized)).is_err());
}
