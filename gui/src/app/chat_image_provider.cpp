#include "app/chat_image_provider.h"

#include "app/chat_session.h"
#include "session/preview_image.h"

#include <QBuffer>
#include <QCoroTask>
#include <QImageReader>
#include <QPointer>
#include <QQuickTextureFactory>
#include <QThreadPool>
#include <QSet>
#include <QUrlQuery>

#include <atomic>
#include <memory>
#include <utility>

using namespace Qt::StringLiterals;

namespace
{

constexpr qsizetype CacheLimitBytes = 64 * 1024 * 1024;
constexpr qsizetype FailureLimit = 1024;
constexpr int MaxPreviews = 2;
const QString Unavailable = u"preview_unavailable"_s;
const QString InvalidImage = u"preview_invalid_image"_s;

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

// One delivery channel per consumer, including before registration and after decoding.
class Ticket : public QObject
{
	Q_OBJECT

public:
	explicit Ticket(QSize target) : size(target) {}
	QSize size;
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
		if(const FlightPtr active = m_flights.value(key))
		{
			active->waiting.append(ticket);
			return;
		}
		if(const QString* error = m_errors.object(key); error && !retry)
		{
			emit ticket->fetched({}, *error);
			return;
		}
		const QString id = key.mid(slash + 1);
		auto flight = std::make_shared<Flight>(Flight{key, key.left(slash), id, refgui::session::isPreviewId(id), retry, {ticket}});
		m_flights.insert(key, flight);
		if(!flight->preview)
		{
			fetchTo(flight);
			return;
		}
		m_queue.append(flight);
		drain();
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
	void evict(const QString& prefix, const QSet<QString>& ids, bool previewsOnly)
	{
		emit invalidating(prefix, ids, previewsOnly);
		const QStringList keys = m_cache.keys() + m_errors.keys() + m_flights.keys();
		for(const QString& key : keys)
		{
			if(!matches(key, prefix, ids, previewsOnly))
			{
				continue;
			}
			m_cache.remove(key);
			m_errors.remove(key);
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
		if(flight->preview && flight->retry)
		{
			m_errors.remove(flight->key);
			m_cache.remove(flight->key);
			emit session->previewRetrying(flight->imageId);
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
		if(m_flights.value(flight->key) != flight || m_lookup(flight->sessionId) != session)
		{
			finish(flight, Unavailable);
			co_return;
		}
		if(!result)
		{
			const auto& error = result.error();
			finish(flight, !flight->preview ? error.message : (error.code.isEmpty() ? Unavailable : error.code));
			co_return;
		}
		m_cache.insert(flight->key, new QByteArray(*result), result->size());
		decodeNext(flight, *result);
	}

	void decodeNext(const FlightPtr& flight, const QByteArray& bytes)
	{
		prune(flight);
		if(flight->waiting.isEmpty())
		{
			finish(flight, {});
			return;
		}
		const QSize size = flight->waiting.first()->size;
		m_decoders.start([this, flight, bytes, size] {
			const QImage image = decode(bytes, size, flight->preview);
			QMetaObject::invokeMethod(this, [this, flight, bytes, size, image] {
				decoded(flight, bytes, size, image);
			}, Qt::QueuedConnection);
		});
	}

	void decoded(const FlightPtr& flight, const QByteArray& bytes, const QSize& size, const QImage& image)
	{
		if(image.isNull() || m_flights.value(flight->key) != flight)
		{
			finish(flight, InvalidImage);
			return;
		}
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

	void finish(const FlightPtr& flight, const QString& error)
	{
		if(m_flights.value(flight->key) == flight)
		{
			m_flights.remove(flight->key);
			if(flight->preview && !error.isEmpty())
			{
				m_cache.remove(flight->key);
				m_errors.insert(flight->key, new QString(error));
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
	QCache<QString, QString> m_errors{FailureLimit};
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
	QObject::connect(m_host, &Host::invalidating, response, [id, ticket](const QString& prefix, const QSet<QString>& ids, bool previewsOnly) {
		if(matches(id, prefix, ids, previewsOnly))
		{
			ticket->invalidated = true;
		}
	}, Qt::DirectConnection);
	QMetaObject::invokeMethod(m_host, [host = m_host, id, ticket] { host->fetch(id, ticket); }, Qt::QueuedConnection);
	return response;
}

#include "chat_image_provider.moc"
