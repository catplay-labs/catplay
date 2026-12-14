use super::*;
use openlife_md::proto::{Field, Fields, put_str};
fn fields(body: &[u8]) -> Vec<Field<'_>> {
    let mut fields = Fields::new(body);
    std::iter::from_fn(|| fields.next_field()).collect()
}
#[tokio::test]
async fn production_md_info_advertises_a_supported_mobile_sdk() {
    for version in [1, 2, 4] {
        let link = CarManager::new(Config::default());
        let mut hu = peer::Peer::new(&link).await;
        hu.send(id::HU_PROTOCOL_VERSION, &[8, version, 16, 0]).await;
        hu.send(id::HU_INFO, &[]).await;
        let info = hu.expect(id::MD_INFO).await;
        let info = fields(&info.body);
        for (tag, expected) in [(1, "Android"), (20, "29"), (14, "CatPlay P2L")] {
            assert!(
                info.iter()
                    .any(|f| matches!(f,Field::Bytes{number,value} if *number==tag && *value==expected.as_bytes()))
            );
        }
        assert!(
            info.iter()
                .any(|f| matches!(f, Field::Varint { number: 21, value: 29 }))
        );
        let mut challenge = Vec::new();
        put_str(&mut challenge, 1, "2.0;identity-check");
        hu.send(id::HU_AUTHEN_REQUEST, &challenge).await;
        let response = hu.expect(id::MD_AUTHEN_RESPONSE).await;
        assert!(
            fields(&response.body)
                .iter()
                .any(|f| matches!(f,Field::Bytes{number:1,value} if *value==b"49034ba51334c62175d346120e2d2e84"))
        );
    }
}
