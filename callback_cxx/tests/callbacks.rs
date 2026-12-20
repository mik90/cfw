callback_cxx_macros::define_cxx_bridge! {
    namespace: "cfw::callback_cxx_tests",
    headers: [
        "callback_cxx/tests/input_span_test.hpp",
        "callback_cxx/tests/required_span_test.hpp",
        "callback_cxx/tests/repeated_probe_test.hpp",
        "callback_cxx/tests/iox2_probe_test.hpp",
    ],
    payloads: {},
}

pub const INPUT_SPAN_IN_CHANNEL: &str = "input_span_in";
pub const INPUT_SPAN_OUT_CHANNEL: &str = "input_span_out";
pub const REQUIRED_SPAN_IN_CHANNEL: &str = "required_span_in";
pub const REQUIRED_SPAN_OUT_CHANNEL: &str = "required_span_out";
pub const IOX2_IN_CHANNEL: &str = "iox2_in";
pub const IOX2_OUT_CHANNEL: &str = "iox2_out";
pub const IOX2_EVENT_CHANNEL: &str = "iox2_events";
pub const IOX2_NOTIFY_CHANNEL: &str = "iox2_notify";
pub const IOX2_NOTIFY_SEEN_CHANNEL: &str = "iox2_notify_seen";
pub const IOX2_REPEATED_IN_A: &str = "iox2_rep_in_a";
pub const IOX2_REPEATED_IN_B: &str = "iox2_rep_in_b";
pub const IOX2_REPEATED_EVENT: &str = "iox2_rep_events";
pub const IOX2_REPEATED_OUT_A: &str = "iox2_rep_out_a";
pub const IOX2_REPEATED_OUT_B: &str = "iox2_rep_out_b";
pub const IOX2_REQUIRED_IN_CHANNEL: &str = "iox2_required_in";
pub const IOX2_REQUIRED_EVENT_CHANNEL: &str = "iox2_required_events";
pub const IOX2_REQUIRED_OUT_CHANNEL: &str = "iox2_required_out";
pub const IOX2_SPAN_IN_CHANNEL: &str = "iox2_span_in";
pub const IOX2_REQUIRED_SPAN_IN_CHANNEL: &str = "iox2_required_span_in";
pub const IOX2_SPAN_EVENT_CHANNEL: &str = "iox2_span_events";
pub const IOX2_SPAN_OUT_CHANNEL: &str = "iox2_span_out";

callback_cxx_macros::define_cxx_callback! {
    bridge: ffi,
    name: InputSpanProbe,
    cxx_type: InputSpanProbeCallback,
    factory: make_input_span_probe_callback,
    subscribers: {
        value: InputSpan<u64> { channel: "input_span_in", capacity: 4, trigger: true },
    },
    publishers: {
        report: Output<String> { channel: "input_span_out" },
    },
}

callback_cxx_macros::define_cxx_callback! {
    bridge: ffi,
    name: RequiredSpanProbe,
    cxx_type: RequiredSpanProbeCallback,
    factory: make_required_span_probe_callback,
    subscribers: {
        value: RequiredSpan<u64> { channel: "required_span_in", capacity: 8, trigger: true, min_count: 2 },
    },
    publishers: {
        report: Output<String> { channel: "required_span_out" },
    },
}

callback_cxx_macros::define_cxx_callback! {
    bridge: ffi,
    name: StopProbe,
    cxx_type: StopProbeCallback,
    factory: make_stop_probe_callback,
    subscribers: {},
    publishers: {},
}

callback_cxx_macros::define_cxx_callback! {
    bridge: ffi,
    name: RepeatedProbe,
    cxx_type: RepeatedProbeCallback,
    factory: make_repeated_probe_callback,
    subscribers: {
        required: RepeatedRequiredInput<u64> { capacity: 4, trigger: true },
        optional: RepeatedInput<u64> { capacity: 4 },
    },
    publishers: {
        results: RepeatedOutput<String> { capacity: 2 },
    },
}

callback_cxx_macros::define_cxx_callback! {
    bridge: ffi,
    name: Iox2Probe,
    cxx_type: Iox2ProbeCallback,
    factory: make_iox2_probe_callback,
    subscribers: {
        input: Iox2OptionalInput<u64> { channel: "iox2_in", capacity: 4, keep_across_runs: false },
        events: Iox2Event { channel: "iox2_events", capacity: 4 },
    },
    publishers: {
        output: Iox2Output<u64> { channel: "iox2_out" },
        notify: Iox2NotifyOutput { channel: "iox2_notify" },
    },
}

callback_cxx_macros::define_cxx_callback! {
    bridge: ffi,
    name: Iox2Observer,
    cxx_type: Iox2ObserverCallback,
    factory: make_iox2_observer_callback,
    subscribers: {
        events: Iox2Event { channel: "iox2_notify", capacity: 4 },
    },
    publishers: {
        seen: Iox2Output<u64> { channel: "iox2_notify_seen" },
    },
}

callback_cxx_macros::define_cxx_callback! {
    bridge: ffi,
    name: Iox2RepeatedProbe,
    cxx_type: Iox2RepeatedProbeCallback,
    factory: make_iox2_repeated_probe_callback,
    subscribers: {
        inputs: Iox2RepeatedInput<u64> { capacity: 4, keep_across_runs: false },
        events: Iox2Event { channel: "iox2_rep_events", capacity: 4 },
    },
    publishers: {
        results: Iox2RepeatedOutput<u64> { capacity: 2 },
    },
}

callback_cxx_macros::define_cxx_callback! {
    bridge: ffi,
    name: Iox2RequiredProbe,
    cxx_type: Iox2RequiredProbeCallback,
    factory: make_iox2_required_probe_callback,
    subscribers: {
        required: Iox2RequiredInput<u64> { channel: "iox2_required_in", capacity: 4, keep_across_runs: false },
        events: Iox2Event { channel: "iox2_required_events", capacity: 4 },
    },
    publishers: {
        output: Iox2Output<u64> { channel: "iox2_required_out" },
    },
}

callback_cxx_macros::define_cxx_callback! {
    bridge: ffi,
    name: Iox2SpanProbe,
    cxx_type: Iox2SpanProbeCallback,
    factory: make_iox2_span_probe_callback,
    subscribers: {
        span: Iox2SpanInput<u64> { channel: "iox2_span_in", capacity: 4, keep_across_runs: false },
        required: Iox2RequiredSpanInput<u64> { channel: "iox2_required_span_in", capacity: 4, min_count: 2, keep_across_runs: false },
        events: Iox2Event { channel: "iox2_span_events", capacity: 4 },
    },
    publishers: {
        output: Iox2OutputSpan<u64> { channel: "iox2_span_out", capacity: 4 },
    },
}
