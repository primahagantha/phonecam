#pragma once

#include <string_view>

namespace phonecam {
// Windows appends a localized suffix to MF virtual camera names. Only use
// this fallback when the source CLSID is registered and its DLL exists.
constexpr bool MatchesMfCameraName(std::wstring_view name, bool serverPresent) {
  constexpr std::wstring_view base = L"CamWisp Camera";
  if (!serverPresent || name.substr(0, base.size()) != base) return false;
  name.remove_prefix(base.size());
  return name.empty() || (name.size() > 3 && name.substr(0, 2) == L" (" &&
                          name.find(L')') == name.size() - 1);
}
}  // namespace phonecam
