#pragma once

// Windows guard for the GUI, which cannot link the Rust maintenance library.
// Wire format: ref-win-install store v1. Only read; never recover in-process.
#include <QCryptographicHash>
#include <QDir>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QScopeGuard>
#include <QtEndian>

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>

#include <array>
#include <optional>

namespace refgui::install
{
constexpr auto Key = L"Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\GDNDZZK.ref_is1";

inline QString value(HKEY key, const wchar_t* name)
{
	std::array<wchar_t, 32768> data{};
	DWORD size = static_cast<DWORD>(sizeof(data));
	DWORD type = 0;
	if(RegQueryValueExW(key, name, nullptr, &type, reinterpret_cast<BYTE*>(data.data()), &size) != ERROR_SUCCESS || type != REG_SZ
	   || size < 4 || size % 2 != 0 || data[size / 2 - 1] != 0)
	{
		return {};
	}
	const auto text = QString::fromWCharArray(data.data(), size / 2 - 1);
	return text.contains(u'\0') ? QString{} : text;
}

inline QString clean(QString path)
{
	if(path.startsWith(QStringLiteral("\\\\?\\")))
	{
		path.remove(0, 4);
	}
	return QDir::cleanPath(QDir::fromNativeSeparators(path));
}

inline HANDLE openFile(const QString& path, DWORD share)
{
	return CreateFileW(reinterpret_cast<LPCWSTR>(path.utf16()), GENERIC_READ, share, nullptr, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
}

inline bool ordinary(HANDLE file)
{
	BY_HANDLE_FILE_INFORMATION info{};
	return GetFileInformationByHandle(file, &info) && info.nNumberOfLinks == 1
	       && !(info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY));
}

inline bool matchesId(HANDLE file, const QJsonObject& expected)
{
	FILE_ID_INFO info{};
	if(!GetFileInformationByHandleEx(file, FileIdInfo, &info, static_cast<DWORD>(sizeof(info))) || !info.VolumeSerialNumber)
	{
		return false;
	}
	QJsonArray bytes;
	for(const auto byte : info.FileId.Identifier)
	{
		bytes.append(static_cast<int>(byte));
	}
	return expected.value(QStringLiteral("volume")).toDouble() == static_cast<double>(info.VolumeSerialNumber)
	       && expected.value(QStringLiteral("id")).toArray() == bytes;
}

inline QByteArray readFile(const QString& path, DWORD limit, const QJsonObject* id = nullptr)
{
	const auto file = openFile(path, FILE_SHARE_READ | FILE_SHARE_WRITE);
	if(file == INVALID_HANDLE_VALUE)
	{
		return {};
	}
	const auto close = qScopeGuard([file] { CloseHandle(file); });
	LARGE_INTEGER size{};
	if(!ordinary(file) || (id && !matchesId(file, *id)) || !GetFileSizeEx(file, &size) || size.QuadPart <= 0 || size.QuadPart > limit)
	{
		return {};
	}
	QByteArray bytes(size.QuadPart, Qt::Uninitialized);
	DWORD count = 0;
	if(!ReadFile(file, bytes.data(), static_cast<DWORD>(bytes.size()), &count, nullptr) || count != static_cast<DWORD>(bytes.size()))
	{
		return {};
	}
	return bytes;
}

struct Header
{
	quint64 seq;
	quint32 phase;
};

inline std::optional<Header> header(const QByteArray& slot, const QByteArray& installId)
{
	constexpr quint32 Capacity = 16 * 1024 * 1024;
	const auto* p = slot.constData();
	if(slot.size() != Capacity || !slot.startsWith("REFOWN01") || qFromLittleEndian<quint32>(p + 8) != 1
	   || slot.mid(24, 16).toHex() != installId || qFromLittleEndian<quint32>(p + 44) != 0)
	{
		return {};
	}
	const Header result{qFromLittleEndian<quint64>(p + 16), qFromLittleEndian<quint32>(p + 12)};
	const auto length = qFromLittleEndian<quint32>(p + 40);
	if(result.seq == 0 || result.phase < 1 || result.phase > 8 || length == 0 || length > Capacity - 80
	   || QCryptographicHash::hash(QByteArrayView(p, 48 + length), QCryptographicHash::Sha256) != slot.mid(48 + length, 32))
	{
		return {};
	}
	return result;
}

inline bool validPair(const std::optional<Header>& a, const std::optional<Header>& b)
{
	return a && b && a->seq % 2 == 1 && b->seq % 2 == 0 && (a->seq > b->seq ? a->seq - b->seq : b->seq - a->seq) == 1;
}

inline bool canStart(const QString& control, const QByteArray& id, const QJsonArray& slotIds)
{
	if(slotIds.size() != 2)
	{
		return false;
	}
	const auto first = slotIds.at(0).toObject();
	const auto second = slotIds.at(1).toObject();
	const auto a = header(readFile(control + QStringLiteral("owner.0"), 16 * 1024 * 1024, &first), id);
	const auto b = header(readFile(control + QStringLiteral("owner.1"), 16 * 1024 * 1024, &second), id);
	if(!validPair(a, b))
	{
		return false;
	}
	const auto phase = a->seq > b->seq ? a->phase : b->phase;
	if(phase != 3) // Only an active Preparing writer may coexist with product processes.
	{
		return phase == 2; // Ready
	}
	const auto writer = openFile(control + QStringLiteral("writer.lock"), FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
	if(writer == INVALID_HANDLE_VALUE)
	{
		return GetLastError() == ERROR_SHARING_VIOLATION;
	}
	CloseHandle(writer);
	return false;
}

inline bool enter()
{
	std::array<wchar_t, 32768> image{};
	const auto length = GetModuleFileNameW(nullptr, image.data(), static_cast<DWORD>(image.size()));
	if(!length || length >= image.size())
	{
		return false;
	}
	const auto exe = QString::fromWCharArray(image.data(), length);
	const auto app = exe.left(exe.lastIndexOf(u'\\'));
	const auto marker = app + QStringLiteral("\\.ref-setup");
	const auto attributes = GetFileAttributesW(reinterpret_cast<LPCWSTR>(marker.utf16()));
	if(attributes == INVALID_FILE_ATTRIBUTES && GetLastError() != ERROR_FILE_NOT_FOUND)
	{
		return false;
	}
	HKEY key = nullptr;
	const auto status = RegOpenKeyExW(HKEY_CURRENT_USER, Key, 0, KEY_QUERY_VALUE | KEY_WOW64_64KEY, &key);
	if(status != ERROR_SUCCESS)
	{
		return status == ERROR_FILE_NOT_FOUND && attributes == INVALID_FILE_ATTRIBUTES;
	}
	const auto closeKey = qScopeGuard([key] { RegCloseKey(key); });
	const auto location = value(key, L"InstallLocation");
	if(location.isEmpty() || !QDir::isAbsolutePath(location))
	{
		return false;
	}
	const bool sameApp = !clean(app).compare(clean(location), Qt::CaseInsensitive) || QDir(app) == QDir(location);
	if(attributes == INVALID_FILE_ATTRIBUTES)
	{
		return !sameApp; // independent portable copy
	}
	if(!sameApp || !(attributes & FILE_ATTRIBUTE_DIRECTORY) || (attributes & FILE_ATTRIBUTE_REPARSE_POINT))
	{
		return false;
	}
	const auto control = marker + u'\\';
	const auto run = openFile(control + QStringLiteral("run.lock"), FILE_SHARE_READ);
	if(run == INVALID_HANDLE_VALUE)
	{
		return false;
	}
	// Intentionally held through process teardown (also on the error exit).
	const auto id = value(key, L"RefInstallId");
	const auto bytes = readFile(control + QStringLiteral("identity.json"), 32768);
	const auto owner = QJsonDocument::fromJson(bytes).object();
	const auto uninstall = value(key, L"UninstallString");
	const auto quoted = u'"' + owner.value(QStringLiteral("uninstaller")).toString() + u'"';
#ifdef Q_PROCESSOR_ARM_64
	const auto target = QStringLiteral("aarch64-pc-windows-msvc");
#else
	const auto target = QStringLiteral("x86_64-pc-windows-msvc");
#endif
	return ordinary(run) && matchesId(run, owner.value(QStringLiteral("run")).toObject())
	       && owner.value(QStringLiteral("schema")).toInt() == 1 && owner.value(QStringLiteral("installId")).toString() == id
	       && owner.value(QStringLiteral("appId")).toString() == QStringLiteral("GDNDZZK.ref")
	       && owner.value(QStringLiteral("kind")).toString() == QStringLiteral("all") && owner.value(QStringLiteral("target")).toString() == target
	       && owner.value(QStringLiteral("app")).toString() == app && value(key, L"DisplayName") == QStringLiteral("ref")
	       && (uninstall == quoted || uninstall == quoted + QStringLiteral(" /LOG"))
	       && QCryptographicHash::hash(bytes, QCryptographicHash::Sha256).toHex() == value(key, L"RefOwnerHash").toLatin1()
	       && canStart(control, id.toLatin1(), owner.value(QStringLiteral("slots")).toArray());
}
} // namespace refgui::install
