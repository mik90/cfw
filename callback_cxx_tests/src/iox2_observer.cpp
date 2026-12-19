#include "callback_cxx_tests/iox2_observer_gen/iox2_observer_cxx_bridge.h"

#include <cstdint>

#include "callback_cxx_tests/src/iox2_probe.hpp"

namespace cfw::callback_cxx_tests {

void Iox2ObserverCallback::run(Iox2ObserverCxxInputs& inputs,
                               Iox2ObserverCxxOutputs& outputs,
                               const Context& /*context*/) {
    const std::size_t event_len = inputs.events_len();
    const std::uint64_t event_id =
        event_len > 0 ? inputs.events_event_id(0) : 0;
    const std::uint64_t record_count =
        event_len > 0 ? inputs.events_record_count(0) : 0;
    outputs.seen_value() =
        inputs.events_count() + event_id * 10 + record_count * 100;
    outputs.seen_send();
}

std::unique_ptr<Iox2ObserverCallback> make_iox2_observer_callback() {
    return std::make_unique<Iox2ObserverCallback>();
}

} // namespace cfw::callback_cxx_tests
