//! Advertise only representations the Display socket consumes. Local playback
//! and a separately admitted KVMA session are not display-socket codecs.
#[cfg(any(test, feature = "network"))]
use ozma_protocol::display_method::{ContentRequirement, MethodRegistry, RegisteredMethod};
use ozma_protocol::display_method::{DisplayMethod, Interaction, MethodLocation, RenderingTier};
use ozma_protocol::scene::DisplayCapabilities;

pub const DEFINITION: &str = "application/vnd.ozma.display-definition+json";
pub const SCENE: &str = "application/vnd.ozma.scene+protobuf";

pub fn offer() -> DisplayCapabilities {
    let mut interactions = Vec::new();
    let panel = cfg!(feature = "framebuffer") && !cfg!(feature = "vidaa");
    if !panel || std::env::var_os("OZMA_KEYPAD_DEVICE").is_some() {
        interactions.extend([Interaction::Focus, Interaction::Buttons]);
    }
    if panel && std::env::var_os("OZMA_TOUCH_DEVICE").is_some() {
        interactions.push(Interaction::Touch);
    }
    if !cfg!(feature = "vidaa") && cfg!(feature = "desktop") && !cfg!(feature = "framebuffer") {
        interactions.push(Interaction::Pointer);
    }
    let method = |id: &str, mime: &str, inputs| DisplayMethod {
        id: id.into(),
        accepts: vec![mime.into()],
        schemas: vec![],
        location: MethodLocation::Device,
        outputs: vec!["argb8888".into()],
        interactions: inputs,
        configuration_schema: None,
    };
    DisplayCapabilities {
        methods: vec![
            method("native-widgets", DEFINITION, interactions),
            method("native-scene", SCENE, vec![]),
        ],
        tiers: vec![RenderingTier::NativeWidgets, RenderingTier::RenderedUi],
        resource_budget_bytes: 16 * 1024 * 1024,
        ..Default::default()
    }
}

#[cfg(any(test, feature = "network"))]
pub fn accepts(method: &str, requirement: ContentRequirement) -> bool {
    let mut registry = MethodRegistry::new();
    for offered in offer().methods {
        registry.register(RegisteredMethod::device(offered, "local"));
    }
    registry
        .resolve(&requirement)
        .is_some_and(|r| r.method.id == method)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matching_checks_interactions_and_schema() {
        let mut req = ContentRequirement {
            content_type: DEFINITION.into(),
            schema: None,
            interactions: vec![],
        };
        assert!(accepts("native-widgets", req.clone()));
        assert!(!accepts("native-scene", req.clone()));
        req.schema = Some("unknown".into());
        assert!(!accepts("native-widgets", req.clone()));
        req.schema = None;
        req.interactions.push(Interaction::Pen);
        assert!(!accepts("native-widgets", req));
    }
}
