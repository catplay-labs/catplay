use super::*;
use openlife_md::wire::{AuthenRequest, AuthenResponse, DeviceInfo, Message as _};

#[tokio::test]
async fn production_md_info_advertises_a_supported_mobile_sdk() {
    for version in [1, 2, 4] {
        let link = CarManager::new(Config::default());
        let mut hu = peer::Peer::new(&link).await;
        hu.send(id::HU_PROTOCOL_VERSION, &[8, version, 16, 0]).await;
        hu.send(id::HU_INFO, &[]).await;
        let info = hu.expect(id::MD_INFO).await;
        let info = DeviceInfo::decode(info.body.as_slice()).unwrap();
        assert_eq!(info.os.as_deref(), Some("Android"));
        assert_eq!(info.sdk.as_deref(), Some("29"));
        assert_eq!(info.model.as_deref(), Some("CatPlay P2L"));
        assert_eq!(info.sdk_int, Some(29));
        let challenge = AuthenRequest {
            random_value: "2.0;identity-check".into(),
        };
        hu.send(id::HU_AUTHEN_REQUEST, &challenge.encode_to_vec())
            .await;
        let response = hu.expect(id::MD_AUTHEN_RESPONSE).await;
        let response = AuthenResponse::decode(response.body.as_slice()).unwrap();
        assert_eq!(response.encrypt_value.as_deref(), Some("49034ba51334c62175d346120e2d2e84"));
    }
}
