#include "cxx_fizz_buzz/gen/bridge.rs.h"

#include <array>
#include <cmath>
#include <cstdint>
#include <new>
#include <optional>
#include <stdexcept>
#include <string>
#include <utility>

#include "cxx_fizz_buzz/src/fizz_buzz.hpp"

namespace cfw::fizz_buzz {

void FizzBuzzCallback::run(FizzBuzzCalculatorCxxInputs& inputs,
                       FizzBuzzCalculatorCxxOutputs& outputs,
                       const Context& /*context*/) {
    const std::uint64_t value = inputs.integer();
    std::string result;
    const bool is_fizz = value % 3 == 0;
    const bool is_buzz = value % 5 == 0;
    if (is_fizz && is_buzz) {
        result = "FizzBuzz";
    } else if (is_fizz) {
        result = "Fizz";
    } else if (is_buzz) {
        result = "Buzz";
    } else {
        result = std::to_string(value);
    }
    outputs.fizz_buzz_string_value() = std::move(result);
    outputs.fizz_buzz_string_send();
}

std::unique_ptr<FizzBuzzCallback> make_fizz_buzz_callback() {
    return std::make_unique<FizzBuzzCallback>();
}

void OptionalProbeCallback::run(OptionalProbeCxxInputs& inputs,
                            OptionalProbeCxxOutputs& outputs,
                            const Context& /*context*/) {
    const std::uint64_t* head = inputs.value_try_value();
    if (head == nullptr) {
        return;
    }
    const std::size_t len = inputs.value_len();
    const std::uint64_t first = inputs.value_at(0);
    const std::int64_t published_at = inputs.value_header().published_at;
    inputs.value_pop();

    std::string report = std::to_string(*head);
    report.push_back(':');
    report += std::to_string(len);
    report.push_back(':');
    report += std::to_string(first);
    report.push_back(':');
    report += std::to_string(published_at);
    outputs.report_value() = std::move(report);
    outputs.report_send();
}

std::unique_ptr<OptionalProbeCallback> make_optional_probe_callback() {
    return std::make_unique<OptionalProbeCallback>();
}

void NormCallback::run(NormCalculatorCxxInputs& inputs,
                   NormCalculatorCxxOutputs& outputs,
                   const Context& /*context*/) {
    const cfw::messages::Vec3& value = inputs.value();
    const double length = std::sqrt(value.x * value.x + value.y * value.y +
                                    value.z * value.z);
    if (length == 0.0) {
        throw std::runtime_error("zero-length vector");
    }
    outputs.length_value() = length;
    outputs.length_send();
}

std::unique_ptr<NormCallback> make_norm_callback() {
    return std::make_unique<NormCallback>();
}

void SpanProbeCallback::run(SpanProbeCxxInputs& inputs,
                        SpanProbeCxxOutputs& outputs,
                        const Context& /*context*/) {
    const std::uint64_t count = inputs.count();
    auto span = outputs.numbers_span();

    // The declared span capacity is four.
    std::array<cfw::Output<std::uint64_t>, 4> slots;
    std::size_t entries = 0;
    for (std::uint64_t index = 0; index < count; ++index) {
        std::optional<cfw::Output<std::uint64_t>> entry;
        if (index % 2 == 0) {
            entry = span.take_entry(index);
        } else {
            auto raw = span.take_entry_uninit();
            if (!raw) {
                break;
            }
            entry = std::move(*raw).init<std::uint64_t>(index);
        }
        if (!entry || entries == slots.size()) {
            break;
        }
        slots[entries++] = std::move(*entry);
    }

    // In-place string output: the handle construction uses placement new and
    // owns the value until sent (or destroys it on early return).
    auto label = outputs.label_uninit().init<rust::String>(
        "span:" + std::to_string(entries));
    if (count == 0) {
        return;
    }
    std::move(label).send();

    // Publish the second entry out of order, then the rest in entry order.
    if (entries > 1) {
        std::move(slots[1]).send();
    }
    for (std::size_t index = 0; index < entries; ++index) {
        if (index != 1) {
            std::move(slots[index]).send();
        }
    }
}

std::unique_ptr<SpanProbeCallback> make_span_probe_callback() {
    return std::make_unique<SpanProbeCallback>();
}

} // namespace cfw::fizz_buzz
