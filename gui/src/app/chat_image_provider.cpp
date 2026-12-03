#include "app/chat_image_provider.h"

#include "app/chat_session.h"

#include <QImage>
#include <QPointer>
#include <QQuickTextureFactory>
#include <QCoroTask>
#include <QSet>

#include <utility>

using namespace Qt::StringLiterals;

namespace
{

constexpr qsizetype CacheLimitBytes = 64 * 1024 * 1024;

// Splits "<session id>/<image id>". Returns false when there is no slash.
bool parseId(const QString& id, QString& sessionId, QString& imageId)
{
	const qsizetype slash = id.indexOf(u'/');
	if(slash <= 0 || slash == id.size() - 1)
	{
		return false;
	}
	sessionId = id.left(slash);
	imageId = id.mid(slash + 1);
	return true;
}

// Strips the trailing `:<part>:<n>` fields from `<msg_id>:<part>:<n>` so message IDs containing `:` still match.
QString messageIdFromImageId(const QString& imageId)
{
	const qsizetype lastColon = imageId.lastIndexOf(u':');
	if(lastColon <= 0)
	{
		return imageId.section(u':', 0, 0);
	}
	const qsizetype secondLastColon = imageId.lastIndexOf(u':', lastColon - 1);
	if(secondLastColon <= 0)
	{
		return imageId.left(lastColon);
	}
	return imageId.left(secondLastColon);
}

} // namespace

// Lives on the GUI thread. A request comes in queued from a loader thread; the answer goes
// back through `fetched`, which the response's own thread receives queued.
class ChatImageProvider::Host : public QObject
{
	Q_OBJECT

public:
	explicit Host(SessionLookup lookup)
		: m_lookup(std::move(lookup))
		, m_cache(CacheLimitBytes)
	{
	}

	// Answers with `fetched`, to every response that waits for the key.
	Q_INVOKABLE void fetch(const QString& sessionId, const QString& imageId)
	{
		fetchTo(sessionId, imageId);
	}
	void evictMessages(const QString& sessionId, const QStringList& messageIds)
	{
		for(const QString& messageId : messageIds)
		{
			const QString prefix = sessionId + u'/' + messageId + u':';
			const QSet<QString> keys = m_keysByMsg.take(prefix);
			for(const QString& key : keys)
			{
				m_cache.remove(key);
			}
		}
		pruneStaleKeys();
	}

	void evictSession(const QString& sessionId)
	{
		const QString prefix = sessionId + u'/';
		for(auto it = m_keysByMsg.begin(); it != m_keysByMsg.end();)
		{
			if(it.key().startsWith(prefix))
			{
				for(const QString& key : it.value())
				{
					m_cache.remove(key);
				}
				it = m_keysByMsg.erase(it);
			}
			else
			{
				++it;
			}
		}
		const QStringList cachedKeys = m_cache.keys();
		for(const QString& key : cachedKeys)
		{
			if(key.startsWith(prefix))
			{
				m_cache.remove(key);
			}
		}
	}

	void clearAll()
	{
		m_cache.clear();
		m_keysByMsg.clear();
	}

signals:
	void fetched(const QString& key, const QByteArray& bytes, const QString& error);

private:
	QCoro::Task<> fetchTo(QString sessionId, QString imageId)
	{
		const QString key = sessionId + u'/' + imageId;
		if(const QByteArray* cached = m_cache.object(key))
		{
			emit fetched(key, *cached, {});
			co_return;
		}
		ChatSession* session = m_lookup(sessionId);
		if(session == nullptr)
		{
			emit fetched(key, {}, u"no such session"_s);
			co_return;
		}
		const QPointer<Host> self(this);
		const auto result = co_await session->fetchImage(imageId);
		if(!self)
		{
			co_return;
		}
		if(!result)
		{
			emit fetched(key, {}, result.error());
			co_return;
		}
		if(m_lookup(sessionId) == nullptr)
		{
			emit fetched(key, {}, u"no such session"_s);
			co_return;
		}
		m_cache.insert(key, new QByteArray(*result), static_cast<int>(result->size()));
		pruneStaleKeys();
		const QString prefix = sessionId + u'/' + messageIdFromImageId(imageId) + u':';
		m_keysByMsg[prefix].insert(key);
		emit fetched(key, *result, {});
	}

	void pruneStaleKeys()
	{
		for(auto it = m_keysByMsg.begin(); it != m_keysByMsg.end();)
		{
			it.value().removeIf([this](const QString& key) { return !m_cache.contains(key); });
			if(it.value().isEmpty())
			{
				it = m_keysByMsg.erase(it);
			}
			else
			{
				++it;
			}
		}
	}

	SessionLookup m_lookup;
	QCache<QString, QByteArray> m_cache;
	QHash<QString, QSet<QString>> m_keysByMsg;
};

namespace
{

class Response : public QQuickImageResponse
{
	Q_OBJECT

public:
	Response(QString key, QSize requestedSize)
		: m_key(std::move(key))
		, m_requestedSize(requestedSize)
	{
	}

	QQuickTextureFactory* textureFactory() const override { return QQuickTextureFactory::textureFactoryForImage(m_image); }
	QString errorString() const override { return m_error; }
	void cancel() override
	{
		if(std::exchange(m_done, true))
		{
			return;
		}
		m_error = u"cancelled"_s;
		emit finished();
	}

public slots:
	void onFetched(const QString& key, const QByteArray& bytes, const QString& error)
	{
		if(key != m_key || m_done)
		{
			return; // an answer to another response, or a repeat
		}
		m_done = true;
		m_error = error;
		if(error.isEmpty())
		{
			m_image = QImage::fromData(bytes);
			const bool exceedsRequestedSize = m_requestedSize.isValid() && (m_image.width() > m_requestedSize.width() || m_image.height() > m_requestedSize.height());
			if(m_image.isNull())
			{
				m_error = u"not a picture"_s;
			}
			else if(exceedsRequestedSize)
			{
				m_image = m_image.scaled(m_requestedSize, Qt::KeepAspectRatio, Qt::SmoothTransformation);
			}
		}
		emit finished();
	}

private:
	QString m_key;
	QSize m_requestedSize;
	QImage m_image;
	QString m_error;
	bool m_done = false;
};

} // namespace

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

void ChatImageProvider::clearAll()
{
	m_host->clearAll();
}

QQuickImageResponse* ChatImageProvider::requestImageResponse(const QString& id, const QSize& requestedSize)
{
	auto* response = new Response(id, requestedSize);
	QString sessionId;
	QString imageId;
	if(!parseId(id, sessionId, imageId))
	{
		QMetaObject::invokeMethod(response, "onFetched", Qt::QueuedConnection, Q_ARG(QString, id), Q_ARG(QByteArray, QByteArray()), Q_ARG(QString, u"bad image id"_s));
		return response;
	}
	QObject::connect(m_host, &Host::fetched, response, &Response::onFetched);
	QMetaObject::invokeMethod(m_host, "fetch", Qt::QueuedConnection, Q_ARG(QString, sessionId), Q_ARG(QString, imageId));
	return response;
}

#include "chat_image_provider.moc"
