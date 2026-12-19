#pragma once

#include <cstddef>
#include <cstdint>
#include <optional>
#include <string_view>

namespace cfw {

// Defined by the cxx-generated header for callback_cxx.
struct ChannelNameInterner;
struct CallbackNameInterner;

/// Borrowed view of the executor's channel-name table.
///
/// Lookups are zero-copy: returned names point into the interner and are only
/// valid while the interner table is alive.
struct ChannelNameTable {
    const ChannelNameInterner* interner = nullptr;

    std::size_t size() const noexcept;
    std::optional<std::string_view> name(std::uint32_t id) const;
    std::optional<std::uint32_t> id(std::string_view name) const;
};

/// Borrowed view of the executor's callback-name table.
///
/// Lookups are zero-copy: returned names point into the interner and are only
/// valid while the interner table is alive.
struct CallbackNameTable {
    const CallbackNameInterner* interner = nullptr;

    std::size_t size() const noexcept;
    std::optional<std::string_view> name(std::uint32_t id) const;
    std::optional<std::uint32_t> id(std::string_view name) const;
};

}  // namespace cfw
