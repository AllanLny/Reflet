#pragma once

#include <string>
#include <string_view>

namespace reflet {

// Remote Play OAuth authorize URL, matching chiaki-ng: the Remote Play client,
// the four holepunch scopes and the client device uid.
std::string psn_authorize_url(std::string_view client_duid);

// The four Remote Play scopes requested at authorize/refresh/code exchange.
std::string psn_holepunch_scope();

// Decodes the JWT "scope" claim. Empty when the token is not a JWT or has no scope.
std::string psn_token_scope(std::string_view access_token);

// True for an opaque token that cannot be inspected, or when the JWT contains all
// Remote Play scopes required by the holepunch.
bool psn_token_has_holepunch_scopes(std::string_view access_token);

}  // namespace reflet
