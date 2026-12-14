use super::*;
use serde_json::json;
/// The group as Pi reads it back from the launch flag or `/kota-auto-route`.
fn through_pi(group: &Group) -> Group {
    serde_json::from_str::<Route>(&Route { group: group.clone(), manual: None }.launch_json()).unwrap().group
}
fn clamp(model: &ModelSelection, thinking: &str) -> LocalResult<ResolvedRecruit> {
    Ok(ResolvedRecruit {
        schema: 1,
        provider_id: model.provider_id.clone(),
        model_id: model.model_id.clone(),
        model_arg: format!("{}/{}", model.provider_id, model.model_id),
        thinking_level: if thinking == "max" {
            "high".into()
        } else {
            thinking.into()
        },
        auto_route: None,
    })
}
#[test]
fn all_nineteen_threshold_steps_roundtrip_without_changing_the_default() {
    assert_eq!(DEFAULT_THRESHOLD, 0.5);
    let missing: ShellGroup = serde_yaml::from_str("models: []").unwrap();
    assert_eq!(missing.threshold, 0.5);
    for step in 1..=19 {
        let threshold = f64::from(step) / 20.0;
        assert!(valid_threshold(threshold));
        let group = Group { threshold, ..fixture_group() };
        group.validate().unwrap();
        assert_eq!(through_pi(&group), group);
        let yaml = serde_yaml::to_string(&ShellGroup::from(&group)).unwrap();
        assert_eq!(serde_yaml::from_str::<ShellGroup>(&yaml).unwrap().group(), group);
    }
}
#[test]
fn release_requires_two_valid_models_and_never_a_jev_key() {
    // No Jev store exists here: without Jev the agent stays on one model, so saving and starting pass.
    let group = fixture_group();
    let one = Group {
        models: group.models[..1].to_vec(),
        ..group.clone()
    };
    for invalid in [None, Some(&one)] {
        assert_eq!(gate(invalid).unwrap_err().code, "auto_route_models_required");
    }
    let resolved = resolved(Some(&group)).unwrap();
    assert_eq!(
        (
            resolved.model_arg.as_str(),
            resolved.thinking_level.as_str(),
            resolved.auto_route.as_ref()
        ),
        ("kota/auto", "off", Some(&group))
    );
}
#[test]
fn a_manual_choice_follows_its_model_through_renumbering_and_effort_edits() {
    let mut group = fixture_group();
    group.models.push(RouteModel { id: "model-3".into(), model_id: "plain".into(), thinking_level: "high".into(), ..group.models[0].clone() });
    // fable/reason off, fable/plain off, fable/plain high
    let plain_high = ShellManual::of(&group, "model-3").unwrap();
    assert_eq!(plain_high, ShellManual { model: "fable/plain".into(), effort: "high".into() });
    assert_eq!(plain_high.resolve(&group).as_deref(), Some("model-3"));
    // The editor renumbers cards: the choice keeps its model, not its number.
    let mut reordered = group.clone();
    reordered.models.reverse();
    for (i, m) in reordered.models.iter_mut().enumerate() { m.id = format!("model-{}", i + 1); }
    assert_eq!(plain_high.resolve(&reordered).as_deref(), Some("model-1"));
    // An effort edit keeps the choice while one card of that model is left; two leave it ambiguous.
    let reason = ShellManual { model: "fable/reason".into(), effort: "max".into() };
    assert_eq!(reason.resolve(&group).as_deref(), Some("model-1"));
    assert_eq!(ShellManual { model: "fable/plain".into(), effort: "max".into() }.resolve(&group), None);
    assert_eq!(ShellManual { model: "fable/gone".into(), effort: "off".into() }.resolve(&group), None);
    assert_eq!(ShellManual { model: "no-slash".into(), effort: "off".into() }.resolve(&group), None);
    // A save stores exactly the card used, drops a choice nothing matches, and writes nothing when unchanged.
    assert_eq!(settle_manual(&group, None, Some(&reason)), (Some("model-1".into()), Some(Some(ShellManual::of(&group, "model-1").unwrap()))));
    let gone = ShellManual { model: "fable/gone".into(), effort: "off".into() };
    assert_eq!(settle_manual(&group, None, Some(&gone)), (None, Some(None)));
    assert_eq!(settle_manual(&group, None, Some(&plain_high)), (Some("model-3".into()), None));
    assert_eq!(settle_manual(&group, None, None), (None, None));
    assert_eq!(settle_manual(&group, Some(None), Some(&plain_high)), (None, Some(None)));
    // `manual` in a set_model request: absent keeps, null is Auto, a card of the group saves it.
    assert_eq!(requested_manual(&json!({}), &group).unwrap(), None);
    assert_eq!(requested_manual(&json!({"manual":null}), &group).unwrap(), Some(None));
    assert_eq!(requested_manual(&json!({"manual":"model-3"}), &group).unwrap(), Some(Some(plain_high)));
    for bad in [json!({"manual":"model-4"}), json!({"manual":3})] {
        assert_eq!(requested_manual(&bad, &group).unwrap_err().code, "auto_route_invalid");
    }
    // Pi receives the group and the card in one payload, and only a card of that group.
    let route = Route { group: group.clone(), manual: Some("model-2".into()) };
    route.validate().unwrap();
    assert_eq!(serde_json::to_value(&route).unwrap()["manual"], "model-2");
    assert!(!Route { manual: None, ..route.clone() }.launch_json().contains("manual"));
    assert_eq!(Route { manual: Some("model-4".into()), ..route.clone() }.validate().unwrap_err().code, "auto_route_invalid");
    assert!(serde_json::from_value::<Route>(json!({"group":group,"extra":1})).is_err());
}
#[test]
fn validation_is_whole_and_unicode_bounded() {
    let base = fixture_group();
    for (field, value, code) in [
        ("providerId", "kota", "model_not_found"),
        ("providerId", "a/b", "model_not_found"),
        ("modelId", "", "model_not_found"),
        ("thinkingLevel", "huge", "thinking_invalid"),
        ("id", "model-4", "auto_route_invalid"),
        ("intent", &"😀".repeat(201), "auto_route_invalid"),
    ] {
        let mut json = serde_json::to_value(&base).unwrap();
        json["models"][0][field] = value.into();
        let bad: Group = serde_json::from_value(json).unwrap();
        assert_eq!(gate(Some(&bad)).unwrap_err().code, code);
    }
    for threshold in [-0.05, 0.0, 0.025, 0.049, 0.051, 0.49, 0.86, 0.951, 1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            Group {
                threshold,
                ..base.clone()
            }
            .validate()
            .unwrap_err()
            .code,
            "auto_route_invalid"
        );
    }
    assert!(Group {
        default_model: "missing".into(),
        ..base.clone()
    }
    .validate()
    .is_err());
    let mut long = base.clone();
    long.models[0].intent = "😀".repeat(200);
    long.validate().unwrap();
    for count in [2, 3, 4, 5, 6] {
        let mut group = base.clone();
        while group.models.len() < count {
            let mut model = group.models[0].clone();
            model.id = format!("model-{}", group.models.len() + 1);
            group.models.push(model);
        }
        group.validate().unwrap();
    }
    assert!(
        serde_json::from_value::<Group>(json!({"serious":null,"casual":null})).is_err(),
        "no pair migration"
    );
}
#[test]
fn six_models_and_the_sixth_default_roundtrip_but_seven_are_rejected() {
    let mut group = fixture_group();
    group.models = (1..=6)
        .map(|n| RouteModel {
            id: format!("model-{n}"),
            model_id: format!("family/model:{n}"),
            intent: format!("Intent {n}"),
            ..group.models[0].clone()
        })
        .collect();
    group.default_model = "model-6".into();
    group.validate().unwrap();
    assert_eq!(
        through_pi(&group),
        group
    );
    let yaml = serde_yaml::to_string(&ShellGroup::from(&group)).unwrap();
    assert_eq!(
        serde_yaml::from_str::<ShellGroup>(&yaml).unwrap().group(),
        group
    );
    group.models.push(RouteModel {
        id: "model-7".into(),
        ..group.models[0].clone()
    });
    assert_eq!(group.validate().unwrap_err().code, "auto_route_invalid");
}
#[test]
fn confirm_queries_only_new_physical_configs_and_keeps_user_intents() {
    let saved = fixture_group();
    let mut requested = saved.clone();
    requested.models.reverse();
    for (i, m) in requested.models.iter_mut().enumerate() {
        m.id = format!("model-{}", i + 1);
        m.intent = "New intent".into();
    }
    requested.default_model = "model-2".into();
    requested.threshold = 0.7;
    assert_eq!(
        confirm(&requested, Some(&saved), |_, _| panic!(
            "metadata changes need no Pi IO"
        ))
        .unwrap(),
        requested
    );
    requested.models[1].provider_id = "other".into();
    requested.models[1].model_id = "new".into();
    requested.models[1].thinking_level = "max".into();
    let mut calls = 0;
    let confirmed = confirm(&requested, Some(&saved), |m, t| {
        calls += 1;
        clamp(m, t)
    })
    .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(confirmed.models[1].thinking_level, "high");
    assert_eq!(confirmed.models[1].intent, "New intent");
    let bad = Group {
        models: vec![],
        ..saved
    };
    assert_eq!(
        confirm(&bad, None, |_, _| panic!("gate first"))
            .unwrap_err()
            .code,
        "auto_route_models_required"
    );
}
#[test]
fn duplicate_physical_configs_are_clamped_once() {
    let mut group = fixture_group();
    group.models[0].thinking_level = "max".into();
    group.models[1] = RouteModel {
        id: "model-2".into(),
        ..group.models[0].clone()
    };
    let mut calls = 0;
    let result = confirm(&group, None, |m, t| {
        calls += 1;
        clamp(m, t)
    })
    .unwrap();
    assert_eq!(calls, 1);
    assert!(result.models.iter().all(|m| m.thinking_level == "high"));
}
#[test]
fn shell_roundtrips_native_ids_threshold_default_and_verbatim_intent() {
    let mut group = fixture_group();
    group.models[0].provider_id = "openrouter".into();
    group.models[0].model_id = "anthropic/family/claude:beta".into();
    group.models[0].intent = "A: detail\nwith \"quotes\" 😀".into();
    group.default_model = "model-2".into();
    group.threshold = 0.75;
    let shell = ShellGroup::from(&group);
    assert_eq!(shell.group(), group);
    let yaml = serde_yaml::to_string(&shell).unwrap();
    assert_eq!(
        serde_yaml::from_str::<ShellGroup>(&yaml).unwrap().group(),
        group
    );
    assert_eq!(
        through_pi(&group),
        group
    );
    let old: ShellGroup = serde_yaml::from_str("serious:\n  model: no-slash\n").unwrap();
    assert!(old.is_empty());
    let mut damaged = shell;
    damaged.models[0].model = "no-slash".into();
    assert_eq!(damaged.group().models.len(), 2);
    assert!(damaged.group().validate().is_err());
}
