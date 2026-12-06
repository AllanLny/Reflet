// SPDX-License-Identifier: AGPL-3.0-only
// Remote Play PSN authorize URL and token scope checks, following chiaki-ng.

#include "reflet/psn_auth.hpp"

#include "reflet/crypto.hpp"

namespace reflet {

namespace {

constexpr char kClientId[] = "ba495a24-818c-472b-b12d-ff231c1b5745";
constexpr char kRedirect[] =
    "https://remoteplay.dl.playstation.net/remoteplay/redirect";
constexpr char kScopes[] =
    "psn:clientapp referenceDataService:countryConfig.read "
    "pushNotification:webSocket.desktop.connect "
    "sessionManager:remotePlaySession.system.update";

constexpr const char* kRequired[] = {
    "psn:clientapp",
    "referenceDataService:countryConfig.read",
    "pushNotification:webSocket.desktop.connect",
    "sessionManager:remotePlaySession.system.update",
};

std::string percent_encode(std::string_view value) {
  static const char* kHex = "0123456789ABCDEF";
  std::string out;
  for (unsigned char c : value) {
    const bool allowed = (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z') ||
                         (c >= '0' && c <= '9') || c == '-' || c == '.' || c == '_' ||
                         c == '~';
    if (allowed) {
      out.push_back(static_cast<char>(c));
    } else {
      out.push_back('%');
      out.push_back(kHex[c >> 4]);
      out.push_back(kHex[c & 0x0f]);
    }
  }
  return out;
}

std::string base64url_decode(std::string_view value) {
  std::string text(value);
  for (char& c : text) {
    if (c == '-') c = '+';
    else if (c == '_') c = '/';
  }
  while (text.size() % 4 != 0) text.push_back('=');
  Bytes raw = base64_decode(text);
  return std::string(raw.begin(), raw.end());
}

}  // namespace

std::string psn_holepunch_scope() { return kScopes; }

std::string psn_authorize_url(std::string_view client_duid) {
  std::string url =
      "https://auth.api.sonyentertainmentnetwork.com/2.0/oauth/authorize"
      "?service_entity=urn:service-entity:psn&response_type=code&client_id=";
  url += kClientId;
  url += "&redirect_uri=";
  url += percent_encode(kRedirect);
  url += "&scope=";
  url += percent_encode(kScopes);
  url += "&duid=";
  url += percent_encode(client_duid);
  url +=
      "&request_locale=en_US&ui=pr&service_logo=ps&layout_type=popup"
      "&smcid=remoteplay&prompt=always&PlatformPrivacyWs1=minimal&";
  return url;
}

std::string psn_token_scope(std::string_view access_token) {
  const std::size_t first = access_token.find('.');
  if (first == std::string_view::npos) return {};
  const std::size_t second = access_token.find('.', first + 1);
  if (second == std::string_view::npos) return {};

  const std::string payload =
      base64url_decode(access_token.substr(first + 1, second - first - 1));
  const std::string key = "\"scope\"";
  std::size_t key_pos = payload.find(key);
  if (key_pos == std::string::npos) return {};
  std::size_t colon = payload.find(':', key_pos + key.size());
  if (colon == std::string::npos) return {};
  std::size_t quote = payload.find('"', colon + 1);
  if (quote == std::string::npos) return {};

  std::string scope;
  for (std::size_t i = quote + 1; i < payload.size(); ++i) {
    const char c = payload[i];
    if (c == '"') break;
    if (c == '\\' && i + 1 < payload.size()) {
      scope.push_back(payload[++i]);
      continue;
    }
    scope.push_back(c);
  }
  return scope;
}

bool psn_token_has_holepunch_scopes(std::string_view access_token) {
  if (access_token.find('.') == std::string_view::npos) return true;
  const std::string scope = psn_token_scope(access_token);
  if (scope.empty()) return false;
  for (const char* required : kRequired) {
    if (scope.find(required) == std::string::npos) return false;
  }
  return true;
}

}  // namespace reflet
