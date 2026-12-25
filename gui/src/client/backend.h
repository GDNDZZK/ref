#pragma once

#include "client/endpoint.h"
#include "client/launcher.h"
#include "client/mock_backend.h"
#include "client/server_client.h"
#include "client/stop_source.h"

#include <QCoroTask>
#include <QObject>
#include <QString>
#include <QStringList>

#include <memory>
#include <optional>

namespace refgui::client
{

// The connection to the backend over the whole life of the program: finds or starts the
// backend, connects, and when the connection drops tries again until it is back. Whoever
// uses the connection learns of each (re)connection from `connected()` and takes up where
// it left off, e.g. attaches its session again.
class Backend : public QObject
{
	Q_OBJECT
	Q_PROPERTY(State state READ state NOTIFY stateChanged)

public:
	enum class State
	{
		Connecting,
		StartingBackend, // a backend we started is booting
		Connected,
		Disconnected, // waiting to try again; `reason()` says why
	};
	Q_ENUM(State)

	struct Mode
	{
		struct Shared
		{
		}; // find the running backend or start one
		struct Remote
		{
			Endpoint endpoint;
		}; // this one, never start anything
		struct Mock
		{
		}; // a private ref-server --mock
	};
	using Source = std::variant<Mode::Shared, Mode::Remote, Mode::Mock>;

	// `cwd` is what Hello tells the backend.
	Backend(Source source, QString cwd, QObject* parent = nullptr);
	~Backend() override;

	// Starts connecting. Call once.
	void start();
	// Replaces the backend source, cancels any active connection/reconnect loop, and reconnects.
	void switchSource(Source source);
	const Source& source() const { return m_source; }
	// Closes the connection for good; pending requests fail first. Call before destroying
	// whatever awaits them. Also ends the connecting loop; the destructor does this too.
	void shutdown();

	// `start()` and again whenever it changes (the new value is used on reconnecting). A running
	// connection is told with ServerClient::setNotify.
	void setNotifyKinds(QList<proto::NotifyFrame::Kind> kinds) { m_notifyKinds = std::move(kinds); }

	ServerClient& client() { return m_client; }
	State state() const { return m_state; }
	const QString& reason() const { return m_reason; }
	const proto::HelloResult& hello() const { return m_hello; }
	// What Hello of the current connection asked for; `setNotifyKinds` may have changed since.
	const QList<proto::NotifyFrame::Kind>& helloNotifyKinds() const { return m_helloNotifyKinds; }
	// The sessions the backend offers to bring back because they were open when it last stopped;
	// nullopt once the offer was answered or dropped.
	const std::optional<proto::RestoreOffer>& restoreOffer() const { return m_restoreOffer; }
	bool isRestoreOffered(const QString& sessionId) const;

signals:
	void stateChanged();
	// The connection is up and Hello is done.
	void connected();
	void loopCancelled();
	// The offer of restoreOffer() changed: Hello announced one, or it was answered or dropped.
	// `restoredIds` are the sessions the answer brought back; `previousViewed` is the `viewed` of
	// the offer that was replaced, empty when there was none.
	void restoreOfferChanged(QStringList restoredIds, QString previousViewed);

private:
	QCoro::Task<> run(quint64 generation, std::shared_ptr<StopSource> stop);
	QCoro::Task<std::expected<Endpoint, QString>> connectOnce(quint64 generation, StopSource& stop);
	QCoro::Task<launcher::ConnectAttempt> tryConnect(const Endpoint& endpoint, std::chrono::milliseconds timeout);
	QCoro::Task<std::expected<Endpoint, QString>> startMock(quint64 generation, StopSource& stop);
	void setRestoreOffer(std::optional<proto::RestoreOffer> offer, QStringList restoredIds = {});
	void onFrame(const proto::ServerFrame& frame);
	void setState(State state, QString reason = {});

	Source m_source;
	QString m_cwd;
	QList<proto::NotifyFrame::Kind> m_notifyKinds;
	QList<proto::NotifyFrame::Kind> m_helloNotifyKinds;
	ServerClient m_client;
	std::unique_ptr<MockBackend> m_mock;
	proto::HelloResult m_hello;
	std::optional<proto::RestoreOffer> m_restoreOffer;
	State m_state = State::Connecting;
	QString m_reason;
	bool m_started = false;
	bool m_stopping = false;
	quint64 m_generation = 0;
	std::shared_ptr<StopSource> m_stop; // ends every wait of the connecting loop
};

} // namespace refgui::client
