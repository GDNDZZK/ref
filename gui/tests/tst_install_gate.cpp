#include "../src/app/install_gate.h"

#include <string_view>

#define WIN32_LEAN_AND_MEAN
#include <windows.h>

namespace
{
using refgui::install::allowed;

constexpr int Blocked = 40;
constexpr int Portable = 41;
constexpr int Managed = 42;
constexpr int InvalidCommand = 50;
constexpr int InvalidResult = 51;
constexpr int HoldFailed = 52;

int report()
{
	const auto result = refgui::install::enter();
	switch(result)
	{
	case 0: return !allowed(result) ? Blocked : InvalidResult;
	case 1: return allowed(result) ? Portable : InvalidResult;
	case 2: return allowed(result) ? Managed : InvalidResult;
	default: return InvalidResult;
	}
}

bool waitForRelease()
{
	const auto input = GetStdHandle(STD_INPUT_HANDLE);
	const auto output = GetStdHandle(STD_OUTPUT_HANDLE);
	if(GetFileType(input) != FILE_TYPE_PIPE || GetFileType(output) != FILE_TYPE_PIPE)
	{
		return false;
	}

	// The parent tests shared and exclusive access between R (ready) and Q (quit).
	DWORD count = 0;
	if(!WriteFile(output, "R", 1, &count, nullptr) || count != 1)
	{
		return false;
	}

	constexpr ULONGLONG TimeoutMs = 60000;
	constexpr DWORD PollMs = 10;
	const auto start = GetTickCount64();
	while(GetTickCount64() - start < TimeoutMs)
	{
		DWORD available = 0;
		if(!PeekNamedPipe(input, nullptr, 0, nullptr, &available, nullptr))
		{
			return false;
		}
		if(available)
		{
			char command = 0;
			return ReadFile(input, &command, 1, &count, nullptr) && count == 1 && command == 'Q';
		}
		Sleep(PollMs);
	}
	return false;
}
} // namespace

int WINAPI wWinMain(HINSTANCE, HINSTANCE, PWSTR args, int)
{
	const std::wstring_view command(args);
	if(command == L"--self-test")
	{
		const bool acceptsKnown = allowed(1) && allowed(2);
		const bool rejectsOthers = !allowed(0) && !allowed(-1) && !allowed(3);
		return acceptsKnown && rejectsOthers ? 0 : InvalidResult;
	}
	if(command == L"--report")
	{
		return report();
	}
	if(command == L"--hold")
	{
		return report() == Managed && waitForRelease() ? Managed : HoldFailed;
	}
	return InvalidCommand;
}
