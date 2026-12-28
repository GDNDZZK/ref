#pragma once

#include <QString>

#include <expected>

// The outcome of a request, as plain data. Every layer above client may use this header;
// it does no I/O.
namespace refgui::client
{

// The reason a request failed: the backend's message and optional machine-readable code.
struct Failure
{
	QString message;
	QString code{};
	// Local provenance only; transport and response parsing errors can also have no code.
	bool serverRejected = false;

	Failure() = default;
	Failure(QString text, QString errorCode = {})
		: message(std::move(text))
		, code(std::move(errorCode))
	{
	}
	operator const QString&() const { return message; }
	bool operator==(const Failure& other) const { return message == other.message && code == other.code; }
};

// The result of a request: the answer, or the reason it failed (the backend's error text,
// or one of the two below).
template<typename T>
using Result = std::expected<T, Failure>;

// The errors of a request that got no answer because there was no connection, or it went.
inline const QString NotConnected = QStringLiteral("not connected");
inline const QString ConnectionClosed = QStringLiteral("connection closed");

// Whether `error` says the connection is gone, as opposed to the backend refusing.
inline bool isConnectionLost(const QString& error)
{
	return error == NotConnected || error == ConnectionClosed;
}

// Returns a failed Result payload for an operation blocked in read-only observer mode.
inline std::unexpected<Failure> readOnlyFailure(QString message)
{
	return std::unexpected(Failure{std::move(message), QStringLiteral("read_only")});
}

} // namespace refgui::client
