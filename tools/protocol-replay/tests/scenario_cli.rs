use std::process::Command;

#[test]
fn missing_scenario_fails_without_starting_a_server() {
    let output = Command::new(env!("CARGO_BIN_EXE_protocol-replay"))
        .args(["scenario", "--data", ".", "missing-offline-scenario.toml"])
        .output()
        .expect("run protocol-replay");
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("scenario:"));
}

#[test]
fn offline_scenario_loads_the_expected_actions() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../sl-bot/scenarios/offline-control-regression.toml");
    let scenario = sl_bot::Scenario::load(&path).expect("scenario parses");
    for action in ["join", "fpc", "forceclass", "give", "drop", "reconnect"] {
        assert!(
            scenario.steps.iter().any(|step| step.action == action),
            "{action}"
        );
    }
}

#[test]
fn two_bot_scenario_checks_reconnect_and_restarts() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../sl-bot/scenarios/two-bot-reconnect-restarts.toml");
    let scenario = sl_bot::Scenario::load(&path).expect("scenario parses");
    assert!(
        scenario
            .steps
            .iter()
            .any(|step| step.action == "join" && step.bot == 1)
    );
    for bot in [0, 1] {
        assert!(
            scenario
                .steps
                .iter()
                .any(|step| step.action == "wait_assigned_role" && step.bot == bot)
        );
    }
    assert!(
        scenario
            .steps
            .iter()
            .any(|step| step.action == "reconnect" && step.bot == 1)
    );
    assert_eq!(
        scenario
            .steps
            .iter()
            .filter(|step| step.action == "restart")
            .count(),
        2
    );
}
