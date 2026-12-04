#include "mermaid/mermaid_image_provider.h"

#include <QCryptographicHash>
#include <QFont>
#include <QGuiApplication>
#include <QImage>
#include <QMetaObject>
#include <QQuickTextureFactory>

#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::mermaid
{

namespace
{

const QString UrlPrefix = u"image://mermaid/"_s;
const QString DefaultFontFamily = u"sans-serif"_s;
const QString DefaultFontMono = u"monospace"_s;

QString keyFromUrlOrId(const QString& urlOrId)
{
	return urlOrId.startsWith(UrlPrefix) ? urlOrId.sliced(UrlPrefix.size()) : urlOrId;
}

MermaidTheme themeFromVariantMap(const QVariantMap& map)
{
	MermaidTheme theme;
	theme.bg = map.value(u"bg"_s).toString();
	theme.fg = map.value(u"fg"_s).toString();
	theme.line = map.value(u"line"_s).toString();
	theme.accent = map.value(u"accent"_s).toString();
	theme.muted = map.value(u"muted"_s).toString();
	theme.surface = map.value(u"surface"_s).toString();
	theme.surfaceAlt = map.value(u"surfaceAlt"_s).toString();
	theme.border = map.value(u"border"_s).toString();
	theme.error = map.value(u"error"_s).toString();
	theme.fontFamily = map.value(u"fontFamily"_s).toString().trimmed();
	if(theme.fontFamily.isEmpty())
	{
		theme.fontFamily = qGuiApp ? QGuiApplication::font().family() : DefaultFontFamily;
	}
	theme.fontFamilyMono = map.value(u"fontFamilyMono"_s).toString().trimmed();
	if(theme.fontFamilyMono.isEmpty())
	{
		theme.fontFamilyMono = DefaultFontMono;
	}
	return theme;
}

class MermaidImageResponse : public QQuickImageResponse
{
	Q_OBJECT

public:
	MermaidImageResponse(QString key, QSize requestedSize, qreal dpr)
		: m_key(std::move(key))
		, m_requestedSize(requestedSize)
		, m_dpr(dpr)
	{
	}

	QQuickTextureFactory* textureFactory() const override
	{
		return m_image.isNull() ? nullptr : QQuickTextureFactory::textureFactoryForImage(m_image);
	}

	QString errorString() const override
	{
		return m_error;
	}

	void cancel() override
	{
		if(std::exchange(m_done, true))
		{
			return;
		}
		m_error = u"cancelled"_s;
		emit finished();
	}

	void deliver(QImage image, const QString& error)
	{
		if(m_done)
		{
			return;
		}
		m_done = true;
		m_error = error;
		m_image = std::move(image);
		if(m_error.isEmpty() && m_image.isNull())
		{
			m_error = u"Failed to rasterize Mermaid SVG"_s;
		}
		emit finished();
	}

public slots:
	void onDiagramFinished(const QString& key, bool ok, const QByteArray& svg, const QSizeF& logicalSize, const QString& error)
	{
		if(key != m_key || m_done)
		{
			return;
		}
		if(!ok)
		{
			deliver({}, error.isEmpty() ? u"Failed to render diagram"_s : error);
			return;
		}
		QImage image = rasterizeMermaidSvg(svg, logicalSize, m_dpr, m_requestedSize);
		deliver(std::move(image), {});
	}

private:
	QString m_key;
	QSize m_requestedSize;
	qreal m_dpr = 1.0;
	QImage m_image;
	QString m_error;
	bool m_done = false;
};

} // namespace

MermaidService::MermaidService(QObject* parent)
	: QObject(parent)
	, m_devicePixelRatio(qGuiApp ? qGuiApp->devicePixelRatio() : 1.0)
	, m_cache(MaxCachedDiagrams)
	, m_specs(MaxPendingSpecs)
	, m_errors(MaxPendingSpecs)
{
}

MermaidService::~MermaidService()
{
	// Stop and join the worker thread before QObject teardown so queued callbacks
	// on `this` are never posted after destruction begins.
	m_renderer.shutdown();
}

bool MermaidService::isAvailable() const
{
	return m_renderer.isAvailable();
}

qreal MermaidService::devicePixelRatio() const
{
	return m_devicePixelRatio;
}

MermaidRenderer& MermaidService::renderer()
{
	return m_renderer;
}

QString MermaidService::urlFor(const QString& source, const QVariantMap& themeColors)
{
	const MermaidTheme theme = themeFromVariantMap(themeColors);
	const QByteArray payload = theme.cacheKey().toUtf8() + '\0' + source.toUtf8();
	const QByteArray digestHex = QCryptographicHash::hash(payload, QCryptographicHash::Sha256).toHex().left(KeyHexLength);
	const QString key = QString::fromLatin1(digestHex);

	{
		std::lock_guard lock(m_mutex);
		m_specs.insert(key, new DiagramSpec{source, theme}, 1);
	}
	return UrlPrefix + key;
}

QString MermaidService::errorFor(const QString& url) const
{
	const QString key = keyFromUrlOrId(url);
	std::lock_guard lock(m_mutex);
	if(const QString* err = m_errors.object(key))
	{
		return *err;
	}
	if(const CachedEntry* cached = m_cache.object(key); cached != nullptr && !cached->ok)
	{
		return cached->error;
	}
	return {};
}

QString MermaidService::keyForUrl(const QString& url)
{
	return url.startsWith(UrlPrefix) ? url.sliced(UrlPrefix.size()) : QString{};
}

std::optional<MermaidService::CachedEntry> MermaidService::lookupCached(const QString& key) const
{
	std::lock_guard lock(m_mutex);
	if(const CachedEntry* entry = m_cache.object(key))
	{
		return *entry;
	}
	return std::nullopt;
}

std::optional<MermaidService::CachedEntry> MermaidService::lookupCachedByUrl(const QString& url) const
{
	const QString key = keyForUrl(url);
	if(key.isEmpty())
	{
		return std::nullopt;
	}
	return lookupCached(key);
}

void MermaidService::requestRender(const QString& key)
{
	std::optional<DiagramSpec> specCopy;
	std::optional<CachedEntry> cachedCopy;
	bool missingSpec = false;

	{
		std::lock_guard lock(m_mutex);
		if(const CachedEntry* cached = m_cache.object(key))
		{
			cachedCopy = *cached;
		}
		else if(m_inFlight.contains(key))
		{
			return;
		}
		else if(const DiagramSpec* spec = m_specs.object(key))
		{
			specCopy = *spec;
			m_inFlight.insert(key);
		}
		else
		{
			missingSpec = true;
		}
	}

	if(cachedCopy.has_value())
	{
		QMetaObject::invokeMethod(this, [this, key, entry = std::move(*cachedCopy)]() {
			emit diagramFinished(key, entry.ok, entry.svg, entry.logicalSize, entry.error);
		}, Qt::QueuedConnection);
		return;
	}

	if(missingSpec || !specCopy.has_value())
	{
		QMetaObject::invokeMethod(this, [this, key]() {
			emit diagramFinished(key, false, {}, {}, u"Unknown Mermaid diagram key"_s);
		}, Qt::QueuedConnection);
		return;
	}

	m_renderer.renderAsync(specCopy->source, specCopy->theme, [this, key](MermaidRenderResult result) {
		QMetaObject::invokeMethod(this, [this, key, res = std::move(result)]() mutable {
			completeRender(key, std::move(res));
		}, Qt::QueuedConnection);
	});
}

void MermaidService::requestRenderByUrl(const QString& url)
{
	const QString key = keyForUrl(url);
	if(key.isEmpty())
	{
		return;
	}
	requestRender(key);
}

void MermaidService::completeRender(const QString& key, MermaidRenderResult result)
{
	{
		std::lock_guard lock(m_mutex);
		m_inFlight.remove(key);
		m_cache.insert(key, new CachedEntry{result.ok, result.svg, result.logicalSize, result.error}, 1);
		if(result.ok)
		{
			m_errors.remove(key);
		}
		else
		{
			m_errors.insert(key, new QString(result.error), 1);
		}
	}

	if(!result.ok)
	{
		emit diagramFailed(UrlPrefix + key, result.error);
	}
	emit diagramFinished(key, result.ok, result.svg, result.logicalSize, result.error);
}

MermaidImageProvider::MermaidImageProvider(MermaidService* service)
	: QQuickAsyncImageProvider()
	, m_service(service)
	, m_devicePixelRatio(service ? service->devicePixelRatio() : 1.0)
{
}

MermaidImageProvider::~MermaidImageProvider() = default;

QQuickImageResponse* MermaidImageProvider::requestImageResponse(const QString& id, const QSize& requestedSize)
{
	auto* response = new MermaidImageResponse(id, requestedSize, m_devicePixelRatio);
	if(!m_service)
	{
		QMetaObject::invokeMethod(response, [response]() {
			response->deliver({}, u"Mermaid service unavailable"_s);
		}, Qt::QueuedConnection);
		return response;
	}

	if(const std::optional<MermaidService::CachedEntry> cached = m_service->lookupCached(id))
	{
		QImage image = cached->ok
			? rasterizeMermaidSvg(cached->svg, cached->logicalSize, m_devicePixelRatio, requestedSize)
			: QImage{};
		const QString error = cached->ok
			? QString{}
			: (cached->error.isEmpty() ? u"Failed to render diagram"_s : cached->error);
		QMetaObject::invokeMethod(response, [response, img = std::move(image), error]() mutable {
			response->deliver(std::move(img), error);
		}, Qt::QueuedConnection);
		return response;
	}

	QObject::connect(m_service, &MermaidService::diagramFinished, response, &MermaidImageResponse::onDiagramFinished, Qt::QueuedConnection);
	m_service->requestRender(id);
	return response;
}

} // namespace refgui::mermaid

#include "mermaid_image_provider.moc"
