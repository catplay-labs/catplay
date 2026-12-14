use super::*;

fn headers() -> Bytes {
    Bytes::from_static(&[0, 0, 0, 1, 0x67, 0x42, 0, 0x1f, 0, 0, 0, 1, 0x68, 0xce])
}

#[test]
fn aud_and_sei_before_idr_still_receive_original_parameter_sets() {
    let mut sets = ParameterSets::default();
    sets.configure(headers()).unwrap();
    let au = Bytes::from_static(&[0, 0, 0, 1, 9, 0xf0, 0, 0, 0, 1, 6, 5, 0, 0, 0, 1, 0x65, 0x88]);
    let output = sets.prepare(au.clone()).unwrap().unwrap();
    assert_eq!(&output[..headers().len()], headers());
    assert_eq!(&output[headers().len()..], au);
}

#[test]
fn full_inband_parameters_and_normal_slices_are_not_copied_or_duplicated() {
    let mut bytes = headers().to_vec();
    bytes.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88]);
    let au = Bytes::from(bytes);
    let mut sets = ParameterSets::default();
    let prepared = sets.prepare(au.clone()).unwrap().unwrap();
    assert_eq!(prepared.as_ptr(), au.as_ptr());
    let p = Bytes::from_static(&[0, 0, 0, 1, 0x41, 0x9a]);
    assert_eq!(sets.prepare(p.clone()).unwrap().unwrap().as_ptr(), p.as_ptr());
}

#[test]
fn newer_inband_parameters_replace_the_cached_configuration() {
    let mut sets = ParameterSets::default();
    sets.configure(headers()).unwrap();
    let updated = Bytes::from_static(&[0, 0, 0, 1, 0x67, 0x64, 0, 0x1f, 0, 0, 0, 1, 0x68, 0xe9]);
    assert!(sets.prepare(updated.clone()).unwrap().is_none());
    let idr = Bytes::from_static(&[0, 0, 0, 1, 0x65, 0x88]);
    let output = sets.prepare(idr).unwrap().unwrap();
    assert_eq!(&output[..updated.len()], updated);
}

#[test]
fn missing_configuration_and_invalid_annexb_are_protocol_errors() {
    let mut sets = ParameterSets::default();
    assert!(
        sets.prepare(Bytes::from_static(&[0, 0, 0, 1, 0x65, 0x88]))
            .is_err()
    );
    assert!(
        sets.configure(Bytes::from_static(&[0, 0, 0, 1, 0x68, 0xce]))
            .is_err()
    );
    assert!(sets.prepare(Bytes::from_static(&[1, 2, 3])).is_err());
}
