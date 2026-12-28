use ozma_media::OzmaMedia;
use std::collections::HashSet;

#[test]
fn viewer_projection_matches_controller() {
    let fixture = include_str!("../../tests/fixtures/ozma_media.json");
    let media: OzmaMedia = serde_json::from_str(fixture).unwrap();
    let mut visible = HashSet::from([media.identity.clone()]);
    let limited = media.visible_to(&visible).unwrap();
    assert_eq!(limited.metadata.len(), 5);
    assert!(limited.associations.is_empty());
    visible.extend(media.associations.iter().map(|a| a.target.clone()));
    assert_eq!(
        serde_json::to_value(media.visible_to(&visible)).unwrap(),
        serde_json::from_str::<serde_json::Value>(fixture).unwrap()
    );
}
