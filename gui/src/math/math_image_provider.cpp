#include "math/math_image_provider.h"

#include <QCryptographicHash>
#include <QGuiApplication>
#include <QImage>
#include <QMetaObject>
#include <QQuickTextureFactory>

#include <algorithm>
#include <cmath>
#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::math
{

namespace
{

constexpr double DefaultFontSizePx = 15.0;
const QString DefaultFgColor = u"#1d1d1f"_s;
const QString UrlPrefix = u"image://math/"_s;
const QString DefaultRenderError = u"Failed to render formula"_s;
const QString DefaultRasterError = u"Failed to rasterize math SVG"_s;

QString keyFromUrlOrId(const QString& urlOrId)
{
	return urlOrId.startsWith(UrlPrefix) ? urlOrId.sliced(UrlPrefix.size()) : urlOrId;
}

QString normalizeFgColor(const QString& fgColor)
{
	const QString trimmed = fgColor.trimmed();
	return trimmed.isEmpty() ? DefaultFgColor : trimmed;
}

qreal normalizeFontSize(qreal fontSizePx)
{
	return (std::isfinite(fontSizePx) && fontSizePx > 0.0) ? fontSizePx : DefaultFontSizePx;
}

class MathImageResponse : public QQuickImageResponse
{
	Q_OBJECT

public:
	MathImageResponse(QPointer<MathService> service, QString key, QSize requestedSize, qreal dpr)
		: m_service(std::move(service))
		, m_key(std::move(key))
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
			m_error = DefaultRasterError;
		}
		emit finished();
	}

public slots:
	void onFormulaFinished(const QString& key, bool ok, const QByteArray& svg, const QSizeF& logicalSize, const QString& error)
	{
		if(key != m_key || m_done)
		{
			return;
		}
		if(!ok)
		{
			deliver({}, error.isEmpty() ? DefaultRenderError : error);
			return;
		}
		QString rasterError;
		QImage image = rasterizeMathSvg(svg, logicalSize, m_dpr, m_requestedSize, &rasterError);
		if(image.isNull())
		{
			if(m_service)
			{
				m_service->recordError(m_key, rasterError);
			}
			deliver({}, rasterError);
			return;
		}
		deliver(std::move(image), {});
	}

private:
	QPointer<MathService> m_service;
	QString m_key;
	QSize m_requestedSize;
	qreal m_dpr = 1.0;
	QImage m_image;
	QString m_error;
	bool m_done = false;
};

} // namespace

MathService::MathService(QObject* parent)
	: QObject(parent)
	, m_devicePixelRatio(qGuiApp ? qGuiApp->devicePixelRatio() : 1.0)
	, m_cache(MaxCachedBytes)
	, m_specs(MaxPendingSpecs)
	, m_errors(MaxPendingSpecs)
{
}

MathService::~MathService()
{
	// Stop and join the worker thread before QObject teardown so queued callbacks
	// on `this` are never posted after destruction begins.
	m_renderer.shutdown();
}

bool MathService::isAvailable() const
{
	return m_renderer.isAvailable();
}

qreal MathService::devicePixelRatio() const
{
	return m_devicePixelRatio;
}

MathRenderer& MathService::renderer()
{
	return m_renderer;
}

QString MathService::keyFor(const QString& tex, const QString& fgColor, qreal fontSizePx, bool display)
{
	const QString effectiveFg = normalizeFgColor(fgColor);
	const qreal effectiveSize = normalizeFontSize(fontSizePx);
	const QByteArray payload = effectiveFg.toUtf8()
		+ '\0' + QByteArray::number(effectiveSize, 'f', 2)
		+ '\0' + (display ? QByteArrayLiteral("1") : QByteArrayLiteral("0"))
		+ '\0' + tex.toUtf8();
	const QByteArray digestHex = QCryptographicHash::hash(payload, QCryptographicHash::Sha256).toHex().left(KeyHexLength);
	const QString key = QString::fromLatin1(digestHex);

	{
		std::lock_guard lock(m_mutex);
		m_specs.insert(key, new FormulaSpec{tex, effectiveFg, effectiveSize, display}, 1);
		if(!m_cache.contains(key))
		{
			m_errors.remove(key);
		}
	}
	return key;
}

QString MathService::urlFor(const QString& tex, const QString& fgColor, qreal fontSizePx, bool display)
{
	return UrlPrefix + keyFor(tex, fgColor, fontSizePx, display);
}

QString MathService::errorFor(const QString& url) const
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

QString MathService::keyForUrl(const QString& url)
{
	return url.startsWith(UrlPrefix) ? url.sliced(UrlPrefix.size()) : QString{};
}

std::optional<MathService::CachedEntry> MathService::lookupCached(const QString& key) const
{
	std::lock_guard lock(m_mutex);
	if(const CachedEntry* entry = m_cache.object(key))
	{
		return *entry;
	}
	return std::nullopt;
}

std::optional<MathService::CachedEntry> MathService::lookupCachedByUrl(const QString& url) const
{
	const QString key = keyForUrl(url);
	if(key.isEmpty())
	{
		return std::nullopt;
	}
	return lookupCached(key);
}

void MathService::requestRender(const QString& key)
{
	std::optional<FormulaSpec> specCopy;
	std::optional<CachedEntry> cachedCopy;
	bool missingSpec = false;
	const QString missingSpecError = u"Unknown math formula key"_s;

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
		else if(const FormulaSpec* spec = m_specs.object(key))
		{
			specCopy = *spec;
			m_inFlight.insert(key);
		}
		else
		{
			missingSpec = true;
			m_errors.insert(key, new QString(missingSpecError), 1);
		}
	}

	if(cachedCopy.has_value())
	{
		QMetaObject::invokeMethod(this, [this, key, entry = std::move(*cachedCopy)]() {
			emit formulaFinished(key, entry.ok, entry.svg, entry.logicalSize, entry.error);
		}, Qt::QueuedConnection);
		return;
	}

	if(missingSpec || !specCopy.has_value())
	{
		QMetaObject::invokeMethod(this, [this, key, missingSpecError]() {
			emit formulaFailed(UrlPrefix + key, missingSpecError);
			emit formulaFinished(key, false, {}, {}, missingSpecError);
		}, Qt::QueuedConnection);
		return;
	}

	m_renderer.renderAsync(specCopy->tex, specCopy->fgColorHex, specCopy->fontSizePx, specCopy->display, [this, key](MathRenderResult result) {
		QMetaObject::invokeMethod(this, [this, key, res = std::move(result)]() mutable {
			completeRender(key, std::move(res));
		}, Qt::QueuedConnection);
	});
}

void MathService::requestRenderByUrl(const QString& url)
{
	const QString key = keyForUrl(url);
	if(key.isEmpty())
	{
		return;
	}
	requestRender(key);
}

void MathService::completeRender(const QString& key, MathRenderResult result)
{
	{
		std::lock_guard lock(m_mutex);
		m_inFlight.remove(key);
		const qsizetype cost = std::max<qsizetype>(1, result.svg.size());
		m_cache.insert(key, new CachedEntry{result.ok, result.svg, result.logicalSize, result.error}, cost);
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
		emit formulaFailed(UrlPrefix + key, result.error);
	}
	emit formulaFinished(key, result.ok, result.svg, result.logicalSize, result.error);
}

void MathService::recordError(const QString& key, const QString& error)
{
	{
		std::lock_guard lock(m_mutex);
		m_errors.insert(key, new QString(error), 1);
	}
	QMetaObject::invokeMethod(this, [this, key, error]() {
		emit formulaFailed(UrlPrefix + key, error);
	}, Qt::QueuedConnection);
}

MathImageProvider::MathImageProvider(MathService* service)
	: QQuickAsyncImageProvider()
	, m_service(service)
	, m_devicePixelRatio(service ? service->devicePixelRatio() : 1.0)
{
}

MathImageProvider::~MathImageProvider() = default;

QQuickImageResponse* MathImageProvider::requestImageResponse(const QString& id, const QSize& requestedSize)
{
	auto* response = new MathImageResponse(m_service, id, requestedSize, m_devicePixelRatio);
	if(!m_service)
	{
		QMetaObject::invokeMethod(response, [response]() {
			response->deliver({}, u"Math service unavailable"_s);
		}, Qt::QueuedConnection);
		return response;
	}

	if(const std::optional<MathService::CachedEntry> cached = m_service->lookupCached(id))
	{
		QImage image;
		QString error;
		if(cached->ok)
		{
			QString rasterError;
			image = rasterizeMathSvg(cached->svg, cached->logicalSize, m_devicePixelRatio, requestedSize, &rasterError);
			if(image.isNull())
			{
				error = rasterError;
				m_service->recordError(id, error);
			}
		}
		else
		{
			error = cached->error.isEmpty() ? DefaultRenderError : cached->error;
		}
		QMetaObject::invokeMethod(response, [response, img = std::move(image), error]() mutable {
			response->deliver(std::move(img), error);
		}, Qt::QueuedConnection);
		return response;
	}

	QObject::connect(m_service, &MathService::formulaFinished, response, &MathImageResponse::onFormulaFinished, Qt::QueuedConnection);
	m_service->requestRender(id);
	return response;
}

} // namespace refgui::math

#include "math_image_provider.moc"
