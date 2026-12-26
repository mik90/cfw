#include "callback_cxx/src/context_decl.hpp"
#include "callback_cxx/src/lib.rs.h"

namespace cfw {

std::string_view Context::callback_name() const noexcept {
    if (callback_name_data == nullptr) {
        return std::string_view{};
    }
    return std::string_view(callback_name_data, callback_name_len);
}

std::uint32_t Context::callback_id() const noexcept { return callback_id_value; }

void Context::request_stop() const noexcept { ::cfw::request_stop(*this); }

}  // namespace cfw
