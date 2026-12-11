//! Drive the real fixture dispatcher with a controlled vanilla entry action and clocks.

const SHARED: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/shared/Stagehand.lua");
const CLIENT: &str = include_str!("../../../fixtures/StagehandLab/common/media/lua/client/StagehandClient.lua");
const BOUNDARY: &str = include_str!("support/fixture_vehicle_entry.lua");

fn run(case: &str) {
    let mut lua = stagehand::lua::state(None).unwrap();
    for (name, source) in
        [("boundary", BOUNDARY), ("Stagehand.lua", SHARED), ("StagehandClient.lua", CLIENT), ("case", case)]
    {
        let chunk = lua.load(source, name).unwrap_or_else(|err| panic!("{name}: {err}"));
        lua.call(chunk, &[]).unwrap_or_else(|err| panic!("{name}: {}", stagehand::lua::error_text(&err)));
    }
}

#[test]
fn legacy_enter_still_reports_only_queuing_seat_one() {
    run("vehicleEntry.legacy()");
}

#[test]
fn enter_wait_requires_native_perform_and_the_exact_car_seat_and_occupant() {
    run("vehicleEntry.observed()");
}

#[test]
fn enter_wait_defaults_to_the_front_passenger_seat() {
    run("vehicleEntry.default()");
}

#[test]
fn enter_wait_reports_native_stop_without_clearing_other_actions() {
    run("vehicleEntry.interrupted()");
}

#[test]
fn enter_wait_reports_cancellation_before_the_action_starts() {
    run("vehicleEntry.cancelledBeforeStart()");
}

#[test]
fn enter_wait_reports_a_vanilla_queue_refusal() {
    run("vehicleEntry.rejection()");
}

#[test]
fn enter_wait_does_not_accept_a_false_perform_return() {
    run("vehicleEntry.performedFalse()");
}

#[test]
fn enter_wait_checks_for_an_installed_empty_seat_before_moving_or_clearing() {
    run("vehicleEntry.invalidSeats()");
}

#[test]
fn enter_wait_times_out_if_the_car_never_arrives() {
    run("vehicleEntry.discoveryTimeout()");
}

#[test]
fn enter_wait_uses_wall_time_and_report_only_once_even_if_late() {
    run("vehicleEntry.confirmationTimeout()");
}

#[test]
fn enter_wait_reports_loss_of_its_original_survivor() {
    run("vehicleEntry.changedPlayer()");
}

#[test]
fn a_second_enter_wait_cannot_displace_the_original_action() {
    run("vehicleEntry.doesNotDisplaceAnEntry()");
}

#[test]
fn a_second_enter_wait_cannot_displace_discovery_before_its_normal_deadline() {
    run("vehicleEntry.doesNotDisplaceDiscovery()");
}
