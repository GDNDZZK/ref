#include "app/chat_image_provider.h"

#include "app/chat_session.h"
#include "client/result.h"
#include "session/preview_image.h"

#include <QBuffer>
#include <QCoroTask>
#include <QImageReader>
#include <QPointer>
#include <QQuickTextureFactory>
#include <QThreadPool>
#include <QThread>
#include <QSet>
#include <QUrlQuery>

#include <algorithm>
#include <atomic>
#include <memory>
#include <utility>

using namespace Qt::StringLiterals;

namespace
{

constexpr qsizetype CacheLimitBytes = 64 * 1024 * 1024;
constexpr int MaxPreviews = 2;
const QString Unavailable = u"preview_unavailable"_s;
const QString InvalidImage = u"preview_invalid_image"_s;
const QString AttachmentUnavailable = u"attachment_unavailable"_s;

QString attachmentCode(const refgui::client::Failure& failure)
{
	const bool known = failure.code == u"attachment_missing" || failure.code == u"attachment_damaged";
	return failure.serverRejected && known ? failure.code : AttachmentUnavailable;
}

enum class PreviewFailure : quint8 { Generic, ReadOnly, Unbound, Permission, Redirect, Timeout, Busy, Limit, Invalid };

const QStringList FailureCodes = {Unavailable, u"read_only"_s, u"preview_unbound"_s, u"preview_permission"_s, u"preview_redirect"_s,
                                  u"preview_timeout"_s, u"preview_busy"_s, u"preview_limit"_s, InvalidImage};

PreviewFailure failureFor(const QString& code)
{
	const qsizetype index = FailureCodes.indexOf(code);
	return index < 0 ? PreviewFailure::Generic : static_cast<PreviewFailure>(index);
}

QString codeFor(PreviewFailure failure)
{
	return FailureCodes.at(static_cast<qsizetype>(failure));
}

bool splitPreviewKey(const QString& imageId, QString& part, QByteArray& digest)
{
	const qsizetype separator = imageId.lastIndexOf(u':');
	constexpr qsizetype HexDigestSize = 64;
	if(separator < 0 || imageId.size() - separator - 1 != HexDigestSize)
		return false;
	part = imageId.left(separator);
	const qsizetype marker = part.lastIndexOf(u':');
	if(marker <= 0 || !QStringView(part).sliced(marker + 1).startsWith(u'm'))
		return false;
	const QString index = part.mid(marker + 2);
	bool ok = false;
	const int number = index.toInt(&ok);
	if(!ok || number < 0 || QString::number(number) != index)
		return false;
	const QByteArray hex = imageId.right(HexDigestSize).toLatin1();
	digest = QByteArray::fromHex(hex);
	return digest.toHex() == hex;
}

bool matches(const QString& key, const QString& prefix, const QSet<QString>& ids, bool previewsOnly)
{
	if(!key.startsWith(prefix))
	{
		return false;
	}
	if(previewsOnly && !refgui::session::isPreviewId(key))
	{
		return false;
	}
	return ids.isEmpty() || ids.contains(key.section(u':', 0, previewsOnly ? -2 : -3).mid(prefix.size()));
}

QString stripRecognizedQuery(QString key)
{
	const qsizetype slash = key.indexOf(u'/');
	const qsizetype query = key.lastIndexOf(u'?');
	if(slash <= 0 || query <= slash)
	{
		return key;
	}
	const QUrlQuery params(key.mid(query + 1));
	if(params.hasQueryItem(u"retry"_s) || !params.queryItemValue(u"view"_s).isEmpty() || params.hasQueryItem(u"refresh"_s))
	{
		key.truncate(query);
	}
	return key;
}

// One delivery channel per consumer, including before registration and after decoding.
class Ticket : public QObject
{
	Q_OBJECT

public:
	explicit Ticket(QSize target) : size(target) {}
	QSize size;
	bool retry = false;
	std::function<bool()> visible; // GUI thread only
	std::atomic_bool cancelled = false;
	std::atomic_bool invalidated = false;

signals:
	void fetched(const QImage& image, const QString& error);
};
using TicketPtr = std::shared_ptr<Ticket>;

class Response : public QQuickImageResponse, public PreviewRequest
{
public:
	explicit Response(TicketPtr ticket) : m_ticket(std::move(ticket)) {}
	QQuickTextureFactory* textureFactory() const override { return QQuickTextureFactory::textureFactoryForImage(m_image); }
	QString errorString() const override { return m_error; }
	~Response() override { m_ticket->cancelled = true; }
	void setVisibilityCheck(std::function<bool()> check) override { m_ticket->visible = std::move(check); }
	void cancel() override { onFetched({}, u"cancelled"_s); }

	void onFetched(const QImage& image, const QString& error)
	{
		if(m_ticket->cancelled.exchange(true))
		{
			return;
		}
		const bool invalidated = m_ticket->invalidated;
		m_error = invalidated ? Unavailable : error;
		m_image = invalidated ? QImage() : image;
		emit finished();
	}

private:
	TicketPtr m_ticket;
	QImage m_image;
	QString m_error;
};

struct Flight
{
	QString key;
	QString sessionId;
	QString imageId;
	bool preview;
	bool retry;
	QList<TicketPtr> waiting;
	QPointer<ChatSession> session{};
	bool decoded = false;
};
using FlightPtr = std::shared_ptr<Flight>;

QImage decode(QByteArray bytes, const QSize& size, bool preview)
{
	QBuffer buffer(&bytes);
	if(!buffer.open(QIODevice::ReadOnly))
	{
		return {};
	}
	QImageReader reader(&buffer);
	if(preview)
	{
		// SessionController already checked the signature. Never invoke an SVG or document plugin.
		reader.setAutoDetectImageFormat(false);
		reader.setFormat(refgui::session::previewFormat(bytes));
		reader.setAutoTransform(true);
	}
	QImage image = reader.read();
	if(size.isValid() && (image.width() > size.width() || image.height() > size.height()))
	{
		return image.scaled(size, Qt::KeepAspectRatio, Qt::SmoothTransformation);
	}
	return image;
}

} // namespace

// Lives on the GUI thread. A flight owns its tickets through fetch and decode. Replacing
// the flight invalidates late replies even if the next session reuses exactly the same key.
class ChatImageProvider::Host : public QObject
{
	Q_OBJECT

public:
	explicit Host(SessionLookup lookup) : m_lookup(std::move(lookup))
	{
		m_decoders.setMaxThreadCount(MaxPreviews);
	}
	~Host() override { m_decoders.waitForDone(); }

	void fetch(QString key, const TicketPtr& ticket)
	{
		if(ticket->cancelled)
		{
			return;
		}
		const qsizetype slash = key.indexOf(u'/');
		if(ticket->invalidated || slash <= 0 || slash == key.size() - 1)
		{
			emit ticket->fetched({}, Unavailable);
			return;
		}
		const qsizetype query = key.lastIndexOf(u'?');
		const QUrlQuery params(query > slash ? key.mid(query + 1) : QString());
		const bool retry = params.hasQueryItem(u"retry"_s);
		const QString view = params.queryItemValue(u"view"_s);
		if(retry || !view.isEmpty() || params.hasQueryItem(u"refresh"_s))
		{
			key.truncate(query);
		}
		if(!view.isEmpty())
		{
			ticket->visible = [this, view, sid = key.left(slash), id = key.mid(slash + 1)] {
				const auto* session = m_lookup(sid);
				return session && session->previewsReady() && session->previewSelected(view, id);
			};
		}
		ticket->retry = retry;
		if(const FlightPtr active = m_flights.value(key))
		{
			active->waiting.append(ticket);
			return;
		}
		const QString sid = key.left(slash);
		const QString id = key.mid(slash + 1);
		const bool preview = refgui::session::isPreviewId(id);
		if(preview && !retry)
		{
			const QString error = failureCode(sid, id);
			if(!error.isEmpty())
			{
				emit ticket->fetched({}, error);
				return;
			}
		}
		auto flight = std::make_shared<Flight>(Flight{key, sid, id, preview, retry, {ticket}});
		m_flights.insert(key, flight);
		if(!flight->preview)
		{
			fetchTo(flight);
			return;
		}
		m_queue.append(flight);
		drain();
	}

	std::optional<QByteArray> cachedOriginal(const QString& sessionId, const QString& imageId) const
	{
		Q_ASSERT(QThread::currentThread() == thread());
		if(sessionId.isEmpty() || imageId.isEmpty()
		   || sessionId.contains(u'/') || sessionId.contains(u'?')
		   || imageId.contains(u'/') || imageId.contains(u'?'))
		{
			return std::nullopt;
		}
		if(const QByteArray* bytes = m_cache.object(sessionId + u'/' + imageId))
		{
			return *bytes;
		}
		return std::nullopt;
	}

	void evictMessages(const QString& sessionId, const QStringList& messageIds)
	{
		if(!messageIds.isEmpty())
		{
			evict(sessionId + u'/', QSet<QString>(messageIds.begin(), messageIds.end()), false);
		}
	}

	void evictSession(const QString& sessionId)
	{
		evict(sessionId + u'/', {}, false);
	}

	void evictPreviews(const QString& sessionId, const QStringList& parts)
	{
		evict(sessionId.isEmpty() ? QString() : sessionId + u'/', QSet<QString>(parts.begin(), parts.end()), true);
	}

	void clearAll() { evict({}, {}, false); }

signals:
	void invalidating(const QString& prefix, const QSet<QString>& ids, bool previewsOnly);

private:
	QString failureCode(const QString& sid, const QString& imageId) const
	{
		const auto session = m_errors.constFind(sid);
		QString part;
		QByteArray digest;
		if(session == m_errors.cend() || !splitPreviewKey(imageId, part, digest))
			return {};
		const auto failures = session->constFind(part);
		if(failures == session->cend())
			return {};
		const auto error = failures->constFind(digest);
		return error == failures->cend() ? QString() : codeFor(*error);
	}

	void setFailure(const QString& sid, const QString& imageId, const QString& code)
	{
		QString part;
		QByteArray digest;
		if(!splitPreviewKey(imageId, part, digest))
			return;
		if(!code.isEmpty())
		{
			m_errors[sid][part].insert(digest, failureFor(code));
			return;
		}
		auto session = m_errors.find(sid);
		if(session == m_errors.end())
			return;
		auto failures = session->find(part);
		if(failures == session->end())
			return;
		failures->remove(digest);
		if(failures->isEmpty())
			session->erase(failures);
		if(session->isEmpty())
			m_errors.erase(session);
	}

	void evictFailures(const QString& prefix, const QSet<QString>& ids, bool previewsOnly)
	{
		if(prefix.isEmpty())
		{
			m_errors.clear();
			return;
		}
		auto session = m_errors.find(prefix.chopped(1));
		if(session == m_errors.end())
			return;
		if(!ids.isEmpty())
		{
			session->removeIf([&](auto it) {
				return ids.contains(previewsOnly ? it.key() : it.key().section(u':', 0, -2));
			});
		}
		if(ids.isEmpty() || session->isEmpty())
			m_errors.erase(session);
	}

	void evict(const QString& prefix, const QSet<QString>& ids, bool previewsOnly)
	{
		emit invalidating(prefix, ids, previewsOnly);
		evictFailures(prefix, ids, previewsOnly);
		const QStringList keys = m_cache.keys() + m_flights.keys();
		for(const QString& key : keys)
		{
			if(!matches(key, prefix, ids, previewsOnly))
			{
				continue;
			}
			m_cache.remove(key);
			if(const FlightPtr flight = m_flights.take(key))
			{
				m_queue.removeOne(flight);
				for(const TicketPtr& ticket : std::as_const(flight->waiting))
				{
					emit ticket->fetched({}, Unavailable);
				}
			}
		}
	}

	void drain()
	{
		while(m_active < MaxPreviews && !m_queue.isEmpty())
		{
			const FlightPtr flight = m_queue.takeFirst();
			prune(flight);
			flight->waiting.removeIf([](const TicketPtr& ticket) {
				if(!ticket->visible || ticket->visible())
				{
					return false;
				}
				emit ticket->fetched({}, u"preview_offscreen"_s);
				return true;
			});
			if(flight->waiting.isEmpty())
			{
				m_flights.remove(flight->key);
				continue;
			}
			++m_active;
			flight->retry = std::ranges::any_of(flight->waiting, [](const TicketPtr& ticket) { return ticket->retry; });
			fetchTo(flight);
		}
	}

	static void prune(const FlightPtr& flight)
	{
		flight->waiting.removeIf([](const TicketPtr& ticket) { return ticket->cancelled.load(); });
	}

	QCoro::Task<> fetchTo(FlightPtr flight)
	{
		ChatSession* session = m_lookup(flight->sessionId);
		if(!session || (flight->preview && !session->previewsReady()))
		{
			finish(flight, Unavailable);
			co_return;
		}
		flight->session = session;
		if(flight->preview && !flight->retry)
		{
			const QString error = failureCode(flight->sessionId, flight->imageId);
			if(!error.isEmpty())
			{
				finish(flight, error);
				co_return;
			}
		}
		if(flight->preview && flight->retry)
		{
			m_cache.remove(flight->key);
			emit session->previewRetrying(flight->imageId);
			if(!current(flight))
			{
				finish(flight, Unavailable);
				co_return;
			}
		}
		if(const QByteArray* bytes = m_cache.object(flight->key))
		{
			decodeNext(flight, *bytes);
			co_return;
		}
		const QPointer<Host> self(this);
		const auto result = co_await session->fetchImage(flight->imageId);
		if(!self)
		{
			co_return;
		}
		if(!current(flight))
		{
			finish(flight, Unavailable);
			co_return;
		}
		if(!result)
		{
			const auto& failure = result.error();
			finish(flight, flight->preview ? codeFor(failureFor(failure.code)) : attachmentCode(failure), true);
			co_return;
		}
		m_cache.insert(flight->key, new QByteArray(*result), result->size());
		decodeNext(flight, *result, flight->preview && flight->retry);
	}

	bool current(const FlightPtr& flight) const
	{
		return m_flights.value(flight->key) == flight && flight->session && m_lookup(flight->sessionId) == flight->session
		       && (!flight->preview || flight->session->previewsReady());
	}

	void decodeNext(const FlightPtr& flight, const QByteArray& bytes, bool verifyRetry = false)
	{
		prune(flight);
		// A dispatched retry clears the previous failure only after a real decode, even after scrolling away.
		if(flight->waiting.isEmpty() && !verifyRetry)
		{
			// A cancelled fetch with no consumers is not proof of a decodable image.
			finish(flight, {}, flight->decoded);
			return;
		}
		const QSize size = flight->waiting.isEmpty() ? QSize(1, 1) : flight->waiting.first()->size;
		m_decoders.start([this, flight, bytes, size] {
			const QImage image = decode(bytes, size, flight->preview);
			QMetaObject::invokeMethod(this, [this, flight, bytes, size, image] {
				decoded(flight, bytes, size, image);
			}, Qt::QueuedConnection);
		});
	}

	void decoded(const FlightPtr& flight, const QByteArray& bytes, const QSize& size, const QImage& image)
	{
		if(!current(flight))
		{
			finish(flight, Unavailable);
			return;
		}
		if(image.isNull())
		{
			finish(flight, flight->preview ? InvalidImage : AttachmentUnavailable, true);
			return;
		}
		flight->decoded = true;
		if(flight->preview && flight->retry)
			setFailure(flight->sessionId, flight->imageId, {});
		flight->waiting.removeIf([&](const TicketPtr& ticket) {
			if(ticket->size != size)
			{
				return false;
			}
			emit ticket->fetched(image, {});
			return true;
		});
		decodeNext(flight, bytes);
	}

	void finish(const FlightPtr& flight, const QString& error, bool recordResult = false)
	{
		if(m_flights.value(flight->key) == flight)
		{
			const bool notify = recordResult && current(flight);
			m_flights.remove(flight->key);
			if(notify)
			{
				if(!error.isEmpty())
				{
					m_cache.remove(flight->key);
					if(flight->preview)
						setFailure(flight->sessionId, flight->imageId, error);
				}
				if(!flight->preview)
					emit flight->session->attachmentResult(flight->imageId, error);
			}
			for(const TicketPtr& ticket : std::as_const(flight->waiting))
			{
				emit ticket->fetched({}, error);
			}
		}
		if(flight->preview)
		{
			--m_active;
			QMetaObject::invokeMethod(this, &Host::drain, Qt::QueuedConnection);
		}
	}

	SessionLookup m_lookup;
	QCache<QString, QByteArray> m_cache{CacheLimitBytes};
	// Only failed transport IDs in the loaded window. No URLs, error text, or gallery occurrences.
	QHash<QString, QHash<QString, QHash<QByteArray, PreviewFailure>>> m_errors;
	QHash<QString, FlightPtr> m_flights;
	QList<FlightPtr> m_queue;
	int m_active = 0;
	QThreadPool m_decoders;
};

ChatImageProvider::ChatImageProvider(SessionLookup lookup)
	: m_host(new Host(std::move(lookup)))
{
}

ChatImageProvider::~ChatImageProvider()
{
	m_host->deleteLater();
}

QObject* ChatImageProvider::cacheHost() const
{
	return m_host;
}

std::optional<QByteArray> ChatImageProvider::cachedOriginal(const QString& sessionId, const QString& imageId) const
{
	return m_host->cachedOriginal(sessionId, imageId);
}

void ChatImageProvider::evictMessages(const QString& sessionId, const QStringList& messageIds)
{
	m_host->evictMessages(sessionId, messageIds);
}

void ChatImageProvider::evictSession(const QString& sessionId)
{
	m_host->evictSession(sessionId);
}

void ChatImageProvider::evictPreviews(const QString& sessionId, const QStringList& parts)
{
	m_host->evictPreviews(sessionId, parts);
}

void ChatImageProvider::clearAll()
{
	m_host->clearAll();
}

QQuickImageResponse* ChatImageProvider::requestImageResponse(const QString& id, const QSize& requestedSize)
{
	const TicketPtr ticket(new Ticket(requestedSize), [](Ticket* entry) { entry->deleteLater(); });
	auto* response = new Response(ticket);
	QObject::connect(ticket.get(), &Ticket::fetched, response, &Response::onFetched, Qt::QueuedConnection);
	const QString normalizedId = stripRecognizedQuery(id);
	QObject::connect(m_host, &Host::invalidating, response, [normalizedId, ticket](const QString& prefix, const QSet<QString>& ids, bool previewsOnly) {
		if(matches(normalizedId, prefix, ids, previewsOnly))
		{
			ticket->invalidated = true;
		}
	}, Qt::DirectConnection);
	QMetaObject::invokeMethod(m_host, [host = m_host, id, ticket] { host->fetch(id, ticket); }, Qt::QueuedConnection);
	return response;
}

#include "chat_image_provider.moc"
