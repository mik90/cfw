#include "callback_cxx/src/names_decl.hpp"

#include "callback_cxx/src/lib.rs.h"

namespace cfw {

std::size_t ChannelNameTable::size() const noexcept {
    return interner == nullptr ? 0 : interner->count();
}

std::optional<std::string_view> ChannelNameTable::name(std::uint32_t id) const {
    if (interner == nullptr) {
        return std::nullopt;
    }
    const NameLookup lookup = interner->name(id);
    if (!lookup.found) {
        return std::nullopt;
    }
    return std::string_view(lookup.name.data(), lookup.name.size());
}

std::optional<std::uint32_t> ChannelNameTable::id(std::string_view name) const {
    if (interner == nullptr) {
        return std::nullopt;
    }
    const IdLookup lookup = interner->id(rust::Str(name.data(), name.size()));
    if (!lookup.found) {
        return std::nullopt;
    }
    return lookup.id;
}

std::size_t CallbackNameTable::size() const noexcept {
    return interner == nullptr ? 0 : interner->count();
}

std::optional<std::string_view> CallbackNameTable::name(std::uint32_t id) const {
    if (interner == nullptr) {
        return std::nullopt;
    }
    const NameLookup lookup = interner->name(id);
    if (!lookup.found) {
        return std::nullopt;
    }
    return std::string_view(lookup.name.data(), lookup.name.size());
}

std::optional<std::uint32_t> CallbackNameTable::id(std::string_view name) const {
    if (interner == nullptr) {
        return std::nullopt;
    }
    const IdLookup lookup = interner->id(rust::Str(name.data(), name.size()));
    if (!lookup.found) {
        return std::nullopt;
    }
    return lookup.id;
}

} // namespace cfw
