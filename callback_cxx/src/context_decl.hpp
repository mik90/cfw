#pragma once

#include <cstddef>
#include <cstdint>
#include <string_view>

#include "callback_cxx/src/names_decl.hpp"

namespace cfw {

/// Borrowed executor-provided context for one callback invocation.
struct Context {
    std::int64_t now_nanos = 0;
    ChannelNameTable channel_names{};
    CallbackNameTable callback_names{};
    const char* callback_name_data = nullptr;
    std::size_t callback_name_len = 0;
    std::uint32_t callback_id_value = 0;
    const void* stop_context = nullptr;

    /// Registered callback name. Only valid during the C++ `run` call; copy if
    /// retaining it beyond `run`.
    std::string_view callback_name() const noexcept;
    /// Interned ID of the running callback in `callback_names`.
    std::uint32_t callback_id() const noexcept;
    /// Ask the executor running this callback to stop.
    void request_stop() const noexcept;
};

}  // namespace cfw
