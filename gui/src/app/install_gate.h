#pragma once

#include <cstdint>

#if defined(_M_ARM64EC)
#error The Windows startup guard requires a native x64 or ARM64 target.
#endif
#if !defined(_DLL) || defined(_DEBUG)
#error The Windows startup guard requires the release CRT (/MD). Use Release or RelWithDebInfo.
#endif

extern "C" std::int32_t ref_win_enter_product_v1() noexcept;

namespace refgui::install
{
inline std::int32_t enter() noexcept
{
	return ref_win_enter_product_v1();
}

constexpr bool allowed(std::int32_t result) noexcept
{
	constexpr std::int32_t Portable = 1;
	constexpr std::int32_t Managed = 2;
	return result == Portable || result == Managed;
}
} // namespace refgui::install
