use catplay_fb::{AssetCache, AssetCacheError, Canvas};
use catplay_jpeg::DecodeError;

#[test]
fn jpeg_preserves_dimensions_rgba_and_color_order() {
    let mut cache = AssetCache::new();
    cache
        .load_buf("red".into(), include_bytes!("fixtures/red.jpg"))
        .unwrap();
    let surface = cache.get_scaled("red".into(), 8, 5).unwrap();
    assert_eq!((surface.width, surface.height), (8, 5));
    assert_eq!(surface.rgba().len(), 8 * 5 * 4);
    for &p in surface.rgba().as_chunks::<4>().0 {
        assert!(p[0].abs_diff(240) <= 3, "{p:?}");
        assert!(p[1].abs_diff(40) <= 3, "{p:?}");
        assert!(p[2].abs_diff(20) <= 3, "{p:?}");
        assert_eq!(p[3], 255);
    }
}

#[test]
fn progressive_jpeg_is_rejected_without_caching() {
    let mut cache = AssetCache::new();
    assert!(matches!(
        cache.load_buf("red".into(), include_bytes!("fixtures/red-progressive.jpg")),
        Err(AssetCacheError::Jpeg(DecodeError::Unsupported(_)))
    ));
    assert!(matches!(
        cache.get_scaled("red".into(), 8, 5),
        Err(AssetCacheError::AssetNotFound(_))
    ));
}

#[test]
fn grayscale_jpeg_expands_to_opaque_rgba() {
    let mut cache = AssetCache::new();
    cache
        .load_buf("gray".into(), include_bytes!("fixtures/gray.jpg"))
        .unwrap();
    let surface = cache.get_scaled("gray".into(), 7, 3).unwrap();
    assert_eq!((surface.width, surface.height), (7, 3));
    for &p in surface.rgba().as_chunks::<4>().0 {
        assert_eq!(p, [123, 123, 123, 255]);
    }
}

#[test]
fn malformed_jpeg_returns_error_and_does_not_cache_asset() {
    let mut cache = AssetCache::new();
    for data in [b"\xff\xd8\xff".as_slice(), &include_bytes!("fixtures/red.jpg")[..25]] {
        assert!(cache.load_buf("bad".into(), data).is_err());
        assert!(cache.get_scaled("bad".into(), 1, 1).is_err());
    }
}

#[test]
fn png_decoding_still_preserves_pixels() {
    let mut cache = AssetCache::new();
    cache
        .load_buf("png".into(), include_bytes!("fixtures/opaque.png"))
        .unwrap();
    let surface = cache.get_scaled("png".into(), 3, 2).unwrap();
    assert_eq!((surface.width, surface.height), (3, 2));
    for &p in surface.rgba().as_chunks::<4>().0 {
        assert_eq!(p, [40, 80, 120, 255]);
    }
}

#[test]
fn resize_samples_pixel_centers_and_preserves_rgba() {
    let mut surface = catplay_fb::Surface::new(4, 2);
    surface
        .as_rgba_u32()
        .copy_from_slice(&[0x01020304, 2, 3, 4, 5, 6, 7, 0xabcdef00]);
    assert_eq!(surface.resized(2, 1).rgba_u32(), &[6, 0xabcdef00]);
    assert_eq!(
        surface.resized(3, 3).rgba_u32(),
        &[0x01020304, 3, 4, 5, 7, 0xabcdef00, 5, 7, 0xabcdef00]
    );
    assert_eq!(surface.resized(4, 2).rgba(), surface.rgba());
    assert_eq!(surface.resized(0, 3).rgba(), &[] as &[u8]);
    assert_eq!(catplay_fb::Surface::new(0, 0).resized(2, 2).rgba_u32(), &[0; 4]);
}
