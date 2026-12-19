callback_cxx_macros::define_cxx_bridge! {
    namespace: "cfw::callback_cxx_tests",
    headers: [
        "callback_cxx_tests/src/input_span.hpp",
        "callback_cxx_tests/src/repeated_probe.hpp",
    ],
    payloads: {},
}

pub const INPUT_SPAN_IN_CHANNEL: &str = "input_span_in";
pub const INPUT_SPAN_OUT_CHANNEL: &str = "input_span_out";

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
