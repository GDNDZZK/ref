#include "mermaid/mermaid_image_provider.h"
#include "mermaid/svg_preview.h"
#include <QCryptographicHash>
#include <QFont>
#include <QGuiApplication>
#include <QImage>
#include <QMetaObject>
#include <QQuickTextureFactory>
#include <QUrlQuery>

#include <algorithm>
#include <cmath>
#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::mermaid
{

namespace
{

const QString UrlPrefix = u"image://mermaid/"_s;
const QString SvgKeyPrefix = u"svg-v1-"_s;
const QString DefaultFontFamily = u"sans-serif"_s;
const QString DefaultFontMono = u"monospace"_s;
const QString DefaultRenderError = u"Failed to render diagram"_s;
const QString DefaultRasterError = u"Failed to rasterize Mermaid SVG"_s;
const QString SvgUnavailableError = u"SVG preview unavailable"_s;
QString stripQuery(const QString& value)
{
	const qsizetype q = value.indexOf(u'?');
	return q >= 0 ? value.sliced(0, q) : value;
}

QString keyFromUrlOrId(const QString& urlOrId)
{
	const QString trimmed = stripQuery(urlOrId);
	return trimmed.startsWith(UrlPrefix) ? trimmed.sliced(UrlPrefix.size()) : trimmed;
}

qreal dprFromId(const QString& id, qreal fallbackDpr)
{
	const qsizetype q = id.indexOf(u'?');
	if(q < 0)
	{
		return fallbackDpr;
	}
	const QString dprStr = QUrlQuery(id.sliced(q + 1)).queryItemValue(u"dpr"_s);
	if(dprStr.isEmpty())
	{
		return fallbackDpr;
	}
	bool ok = false;
	const qreal parsed = dprStr.toDouble(&ok);
	if(!ok || !std::isfinite(parsed) || parsed <= 0.0)
	{
		return fallbackDpr;
	}
	return std::max<qreal>(1.0, parsed);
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
	MermaidImageResponse(QPointer<MermaidService> service, QString key, QSize requestedSize, qreal dpr)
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
	void onDiagramFinished(const QString& key, bool ok, const QByteArray& svg, const QSizeF& logicalSize, const QString& error)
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
		const DiagramKind kind = MermaidService::kindForKey(m_key);
		QImage image = rasterizeMermaidSvg(svg, logicalSize, m_dpr, m_requestedSize, &rasterError, kind);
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
	QPointer<MermaidService> m_service;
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

QString MermaidService::registerSpec(const QString& key, DiagramSpec spec, qreal dpr)
{
	{
		std::lock_guard lock(m_mutex);
		m_specs.insert(key, new DiagramSpec(std::move(spec)), 1);
		if(!m_cache.contains(key))
		{
			m_errors.remove(key);
		}
	}
	const QString baseUrl = UrlPrefix + key;
	if(std::isfinite(dpr) && dpr > 0.0)
	{
		return baseUrl + u"?dpr=%1"_s.arg(std::max<qreal>(1.0, dpr), 0, 'f', 3);
	}
	return baseUrl;
}

QString MermaidService::urlFor(const QString& source, const QVariantMap& themeColors, qreal dpr)
{
	const MermaidTheme theme = themeFromVariantMap(themeColors);
	const QByteArray payload = theme.cacheKey().toUtf8() + '\0' + source.toUtf8();
	const QByteArray digestHex = QCryptographicHash::hash(payload, QCryptographicHash::Sha256).toHex().left(KeyHexLength);
	const QString key = QString::fromLatin1(digestHex);
	return registerSpec(key, DiagramSpec{source, theme, DiagramKind::Mermaid}, dpr);
}

QString MermaidService::urlForSvg(const QString& source, qreal dpr)
{
	if(source.isEmpty() || source.size() > MaxSvgSourceBytes)
	{
		return {};
	}
	const QByteArray utf8 = source.toUtf8();
	if(utf8.isEmpty() || utf8.size() > MaxSvgSourceBytes)
	{
		return {};
	}
	const QByteArray payload = QByteArrayLiteral("svg-v1:") + utf8;
	const QByteArray digestHex = QCryptographicHash::hash(payload, QCryptographicHash::Sha256).toHex().left(KeyHexLength);
	const QString key = SvgKeyPrefix + QString::fromLatin1(digestHex);
	return registerSpec(key, DiagramSpec{source, {}, DiagramKind::StaticSvg}, dpr);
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
	return url.startsWith(UrlPrefix) ? stripQuery(url.sliced(UrlPrefix.size())) : QString{};
}

bool MermaidService::isSvgKey(const QString& key)
{
	return key.startsWith(SvgKeyPrefix);
}

bool MermaidService::isSvgUrl(const QString& url)
{
	return isSvgKey(keyForUrl(url));
}

DiagramKind MermaidService::kindForKey(const QString& key)
{
	return isSvgKey(key) ? DiagramKind::StaticSvg : DiagramKind::Mermaid;
}

QString MermaidService::completeMermaidPrefix(QStringView source)
{
	const qsizetype lastNl = source.lastIndexOf(u'\n');
	if(lastNl < 0)
	{
		return {};
	}
	const QStringView prefix = source.left(lastNl);
	if(!prefix.trimmed().contains(u'\n'))
	{
		return {};
	}
	return prefix.toString();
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

void MermaidService::enqueueTrial(QObject* owner, const QString& url, const QString& key, TrialRequest pendingRequest)
{
	if(!m_trials.contains(owner))
	{
		m_trials.insert(owner, TrialSlot{});
		connect(owner, &QObject::destroyed, this, [this, owner]() {
			m_trials.remove(owner);
		});
	}

	TrialSlot& slot = m_trials[owner];
	if(!slot.inFlightKey.isEmpty())
	{
		slot.pending = std::move(pendingRequest);
		return;
	}

	if(const std::optional<CachedEntry> entry = lookupCached(key))
	{
		const QPointer<QObject> guard(owner);
		QMetaObject::invokeMethod(this, [this, guard, url, ok = entry->ok]() {
			if(guard)
			{
				emit trialFinished(guard.data(), url, ok);
			}
		}, Qt::QueuedConnection);
		return;
	}

	slot.inFlightKey = key;
	slot.inFlightUrl = url;
	startRender(key, true);
}

void MermaidService::requestTrial(QObject* owner, const QString& source, const QVariantMap& themeColors, qreal dpr)
{
	if(!owner || !isAvailable())
	{
		return;
	}

	const QString prefix = completeMermaidPrefix(source);
	if(prefix.isEmpty())
	{
		return;
	}

	const QString url = urlFor(prefix, themeColors, dpr);
	const QString key = keyForUrl(url);
	enqueueTrial(owner, url, key, TrialRequest{source, themeColors, dpr, DiagramKind::Mermaid});
}

void MermaidService::requestSvgTrial(QObject* owner, const QString& source, qreal dpr)
{
	if(!owner)
	{
		return;
	}
	const std::optional<QString> candidate = completeSvgStreamingPrefix(source);
	if(!candidate.has_value() || candidate->isEmpty())
	{
		return;
	}
	const QString url = urlForSvg(*candidate, dpr);
	if(url.isEmpty())
	{
		return;
	}
	const QString key = keyForUrl(url);
	enqueueTrial(owner, url, key, TrialRequest{source, {}, dpr, DiagramKind::StaticSvg});
}

void MermaidService::cancelTrial(QObject* owner)
{
	if(!owner)
	{
		return;
	}
	if(const auto it = m_trials.find(owner); it != m_trials.end())
	{
		it->inFlightKey.clear();
		it->inFlightUrl.clear();
		it->pending.reset();
	}
}

void MermaidService::requestRender(const QString& key)
{
	startRender(key, false);
}

void MermaidService::startRender(const QString& key, bool trialOnly)
{
	std::optional<DiagramSpec> specCopy;
	std::optional<CachedEntry> cachedCopy;
	bool missingSpec = false;
	bool svgOverloaded = false;
	const bool isSvg = isSvgKey(key);
	const QString missingSpecError = isSvg ? SvgUnavailableError : u"Unknown Mermaid diagram key"_s;

	{
		std::lock_guard lock(m_mutex);
		if(const CachedEntry* cached = m_cache.object(key))
		{
			cachedCopy = *cached;
		}
		else if(m_inFlight.contains(key))
		{
			if(!trialOnly)
			{
				m_trialOnlyKeys.remove(key);
			}
			return;
		}
		else if(const DiagramSpec* spec = m_specs.object(key))
		{
			if(spec->kind == DiagramKind::StaticSvg)
			{
				int activeSvg = 0;
				for(const QString& inFlightKey : std::as_const(m_inFlight))
				{
					if(isSvgKey(inFlightKey))
					{
						++activeSvg;
					}
				}
				if(activeSvg >= MaxInFlightSvg)
				{
					svgOverloaded = true;
				}
			}
			if(!svgOverloaded)
			{
				specCopy = *spec;
				m_inFlight.insert(key);
				if(trialOnly)
				{
					m_trialOnlyKeys.insert(key);
				}
			}
		}
		else
		{
			missingSpec = true;
			if(!trialOnly)
			{
				m_errors.insert(key, new QString(missingSpecError), 1);
			}
		}
	}

	if(cachedCopy.has_value())
	{
		QMetaObject::invokeMethod(this, [this, key, entry = std::move(*cachedCopy)]() {
			emit diagramFinished(key, entry.ok, entry.svg, entry.logicalSize, entry.error);
			finishTrialsForKey(key, entry.ok);
		}, Qt::QueuedConnection);
		return;
	}

	if(svgOverloaded)
	{
		QMetaObject::invokeMethod(this, [this, key, trialOnly]() {
			if(!trialOnly)
			{
				emit diagramFailed(UrlPrefix + key, SvgUnavailableError);
			}
			emit diagramFinished(key, false, {}, {}, SvgUnavailableError);
			finishTrialsForKey(key, false);
		}, Qt::QueuedConnection);
		return;
	}

	if(missingSpec || !specCopy.has_value())
	{
		QMetaObject::invokeMethod(this, [this, key, missingSpecError, trialOnly]() {
			if(!trialOnly)
			{
				emit diagramFailed(UrlPrefix + key, missingSpecError);
			}
			emit diagramFinished(key, false, {}, {}, missingSpecError);
			finishTrialsForKey(key, false);
		}, Qt::QueuedConnection);
		return;
	}

	m_renderer.renderAsync(specCopy->source, specCopy->theme, [this, key](MermaidRenderResult result) {
		QMetaObject::invokeMethod(this, [this, key, res = std::move(result)]() mutable {
			completeRender(key, std::move(res));
		}, Qt::QueuedConnection);
	}, specCopy->kind);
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
	bool trialOnly = false;
	{
		std::lock_guard lock(m_mutex);
		m_inFlight.remove(key);
		trialOnly = m_trialOnlyKeys.remove(key);
		if(result.ok || !trialOnly)
		{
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
	}

	if(!result.ok && !trialOnly)
	{
		emit diagramFailed(UrlPrefix + key, result.error);
	}
	emit diagramFinished(key, result.ok, result.svg, result.logicalSize, result.error);

	finishTrialsForKey(key, result.ok);
}

void MermaidService::finishTrialsForKey(const QString& key, bool ok)
{
	struct CompletedTrial
	{
		QPointer<QObject> owner;
		QString url;
		std::optional<TrialRequest> pending;
	};
	QList<CompletedTrial> completedTrials;
	for(auto it = m_trials.begin(); it != m_trials.end(); ++it)
	{
		TrialSlot& slot = it.value();
		if(slot.inFlightKey == key)
		{
			completedTrials.push_back(CompletedTrial{
				QPointer<QObject>(it.key()),
				std::move(slot.inFlightUrl),
				std::move(slot.pending),
			});
			slot.inFlightKey.clear();
			slot.inFlightUrl.clear();
			slot.pending.reset();
		}
	}

	for(const CompletedTrial& trial : completedTrials)
	{
		if(trial.owner)
		{
			emit trialFinished(trial.owner.data(), trial.url, ok);
		}
		if(trial.owner && trial.pending.has_value())
		{
			if(trial.pending->kind == DiagramKind::StaticSvg)
			{
				requestSvgTrial(trial.owner.data(), trial.pending->source, trial.pending->dpr);
			}
			else
			{
				requestTrial(trial.owner.data(),
				             trial.pending->source,
				             trial.pending->themeColors,
				             trial.pending->dpr);
			}
		}
	}
}

void MermaidService::recordError(const QString& key, const QString& error)
{
	{
		std::lock_guard lock(m_mutex);
		m_errors.insert(key, new QString(error), 1);
	}
	QMetaObject::invokeMethod(this, [this, key, error]() {
		emit diagramFailed(UrlPrefix + key, error);
	}, Qt::QueuedConnection);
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
	const QString key = keyFromUrlOrId(id);
	const qreal effectiveDpr = dprFromId(id, m_devicePixelRatio);
	auto* response = new MermaidImageResponse(m_service, key, requestedSize, effectiveDpr);
	if(!m_service)
	{
		QMetaObject::invokeMethod(response, [response]() {
			response->deliver({}, u"Mermaid service unavailable"_s);
		}, Qt::QueuedConnection);
		return response;
	}

	if(const std::optional<MermaidService::CachedEntry> cached = m_service->lookupCached(key))
	{
		QImage image;
		QString error;
		if(cached->ok)
		{
			QString rasterError;
			const DiagramKind kind = MermaidService::kindForKey(key);
			image = rasterizeMermaidSvg(cached->svg, cached->logicalSize, effectiveDpr, requestedSize, &rasterError, kind);
			if(image.isNull())
			{
				error = rasterError;
				m_service->recordError(key, error);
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

	QObject::connect(m_service, &MermaidService::diagramFinished, response, &MermaidImageResponse::onDiagramFinished, Qt::QueuedConnection);
	m_service->requestRender(key);
	return response;
}

} // namespace refgui::mermaid

#include "mermaid_image_provider.moc"
