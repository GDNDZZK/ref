#include "app/image_export.h"

#include "app/chat_image_provider.h"
#include "app/chat_session.h"
#include "app/markdown_document.h"
#include "app/preview_visibility.h"
#include "app/workspace.h"
#include "mermaid/mermaid_image_provider.h"
#include "session/preview_image.h"

#include <QBuffer>
#include <QClipboard>
#include <QDir>
#include <QFileInfo>
#include <QGuiApplication>
#include <QImageReader>
#include <QImageWriter>
#include <QMetaObject>
#include <QPainter>
#include <QSaveFile>
#include <QStandardPaths>

#include <algorithm>
#include <cmath>
#include <utility>

using namespace Qt::StringLiterals;

namespace
{

constexpr qsizetype MaxLocalImageBytes = 20 * 1024 * 1024;
constexpr qsizetype MaxStoredImageBytes = 48 * 1024 * 1024;
constexpr qint64 MaxDecodePixels = 32LL * 1024LL * 1024LL;
constexpr double DiagramExportScale = 2.0;
constexpr double MaxRasterEdge = 4096.0;
constexpr int DiagramTimeoutMs = 10'000;
constexpr qsizetype MaxBaseNameLength = 64;
constexpr qsizetype MaxDiagramKeyLength = 128;

bool isValidDiagramKey(const QString& key)
{
	if(key.isEmpty() || key.size() > MaxDiagramKeyLength)
	{
		return false;
	}
	for(const QChar ch : key)
	{
		const char16_t u = ch.unicode();
		const bool ok = (u >= u'0' && u <= u'9')
			|| (u >= u'a' && u <= u'z')
			|| (u >= u'A' && u <= u'Z')
			|| ch == u'-' || ch == u'_';
		if(!ok)
		{
			return false;
		}
	}
	return true;
}

bool isWindowsReservedDeviceName(const QString& stem)
{
	const QString upper = stem.toUpper();
	if(upper == u"CON"_s || upper == u"PRN"_s || upper == u"AUX"_s || upper == u"NUL"_s)
	{
		return true;
	}
	if(upper.size() == 4 && (upper.startsWith(u"COM"_s) || upper.startsWith(u"LPT"_s)))
	{
		const QChar digit = upper.at(3);
		return digit >= u'1' && digit <= u'9';
	}
	return false;
}

QString sanitizeBaseName(const QString& raw, const QString& fallback, bool isDiagram)
{
	QString s = raw.trimmed();
	if(s.isEmpty()
	   || s.contains(u"://"_s)
	   || s.startsWith(u"data:"_s, Qt::CaseInsensitive)
	   || s.startsWith(u"image:"_s, Qt::CaseInsensitive)
	   || s.contains(u'?')
	   || s.contains(u'#'))
	{
		return fallback;
	}

	const qsizetype lastSlash = std::max(s.lastIndexOf(u'/'), s.lastIndexOf(u'\\'));
	if(lastSlash >= 0)
	{
		s = s.sliced(lastSlash + 1);
	}

	QString cleaned;
	cleaned.reserve(s.size());
	bool lastWasSpace = false;
	for(const QChar ch : std::as_const(s))
	{
		const char16_t u = ch.unicode();
		if(u < 0x20 || u == 0x7F
		   || ch == u'<' || ch == u'>' || ch == u':' || ch == u'"'
		   || ch == u'/' || ch == u'\\' || ch == u'|' || ch == u'?' || ch == u'*')
		{
			continue;
		}
		if(ch.isSpace())
		{
			if(!lastWasSpace && !cleaned.isEmpty())
			{
				cleaned.append(u' ');
				lastWasSpace = true;
			}
			continue;
		}
		cleaned.append(ch);
		lastWasSpace = false;
	}

	auto trimEdgeDotsAndSpaces = [](QString& value) {
		while(!value.isEmpty() && (value.front().isSpace() || value.front() == u'.'))
		{
			value.remove(0, 1);
		}
		while(!value.isEmpty() && (value.back().isSpace() || value.back() == u'.'))
		{
			value.chop(1);
		}
	};

	trimEdgeDotsAndSpaces(cleaned);

	static const QStringList StrippedExtensions = {
		u".png"_s, u".jpg"_s, u".jpeg"_s, u".gif"_s, u".webp"_s,
		u".svg"_s, u".svgz"_s, u".bmp"_s, u".tif"_s, u".tiff"_s,
		u".ico"_s, u".avif"_s, u".heic"_s, u".pdf"_s, u".html"_s,
		u".htm"_s, u".xml"_s, u".js"_s, u".mjs"_s, u".cjs"_s,
		u".exe"_s, u".bat"_s, u".cmd"_s, u".ps1"_s, u".sh"_s,
		u".com"_s, u".msi"_s, u".scr"_s,
	};
	bool stripped = true;
	while(stripped && !cleaned.isEmpty())
	{
		stripped = false;
		for(const QString& ext : StrippedExtensions)
		{
			if(cleaned.size() > ext.size() && cleaned.endsWith(ext, Qt::CaseInsensitive))
			{
				cleaned.chop(ext.size());
				trimEdgeDotsAndSpaces(cleaned);
				stripped = true;
				break;
			}
		}
	}

	if(cleaned.size() > MaxBaseNameLength)
	{
		qsizetype cut = MaxBaseNameLength;
		if(cut > 0 && cleaned.at(cut - 1).isHighSurrogate())
		{
			--cut;
		}
		cleaned.truncate(cut);
		trimEdgeDotsAndSpaces(cleaned);
	}

	if(cleaned.isEmpty())
	{
		return fallback;
	}
	const qsizetype dotPos = cleaned.indexOf(u'.');
	const QString deviceCheck = dotPos > 0 ? cleaned.left(dotPos) : cleaned;
	if(isWindowsReservedDeviceName(deviceCheck))
	{
		return fallback;
	}
	if(isDiagram
	   && (cleaned.compare(u"mermaid"_s, Qt::CaseInsensitive) == 0
	       || cleaned.compare(u"svg"_s, Qt::CaseInsensitive) == 0))
	{
		return fallback;
	}
	return cleaned;
}

QString suggestedDirectory()
{
	QString dir = QStandardPaths::writableLocation(QStandardPaths::PicturesLocation);
	if(dir.isEmpty() || !QDir(dir).exists())
	{
		dir = QStandardPaths::writableLocation(QStandardPaths::DownloadLocation);
	}
	if(dir.isEmpty() || !QDir(dir).exists())
	{
		dir = QStandardPaths::writableLocation(QStandardPaths::HomeLocation);
	}
	if(dir.isEmpty())
	{
		dir = QDir::homePath();
	}
	return dir;
}

QString defaultExtensionFor(const QByteArray& format)
{
	if(format == "jpeg")
	{
		return u"jpg"_s;
	}
	if(format == "gif")
	{
		return u"gif"_s;
	}
	if(format == "webp")
	{
		return u"webp"_s;
	}
	if(format == "svg")
	{
		return u"svg"_s;
	}
	return u"png"_s;
}

bool suffixMatchesBitmapFormat(const QString& lowerSuffix, const QByteArray& format)
{
	if(format == "png")
	{
		return lowerSuffix == u"png"_s;
	}
	if(format == "jpeg")
	{
		return lowerSuffix == u"jpg"_s || lowerSuffix == u"jpeg"_s;
	}
	if(format == "gif")
	{
		return lowerSuffix == u"gif"_s;
	}
	if(format == "webp")
	{
		return lowerSuffix == u"webp"_s;
	}
	return false;
}

struct ParsedDataUrl
{
	QByteArray format;
	QByteArray bytes;
};

std::expected<ParsedDataUrl, QString> decodeLocalDataUrl(const QString& url)
{
	static constexpr QLatin1StringView Prefix("data:image/");
	if(!url.startsWith(Prefix, Qt::CaseInsensitive))
	{
		return std::unexpected(u"invalid_source"_s);
	}
	const qsizetype comma = url.indexOf(u',');
	if(comma <= Prefix.size())
	{
		return std::unexpected(u"invalid_source"_s);
	}
	const QString header = url.sliced(Prefix.size(), comma - Prefix.size()).toLower();
	QByteArray expectedFormat;
	if(header == u"png;base64"_s)
	{
		expectedFormat = "png";
	}
	else if(header == u"jpeg;base64"_s)
	{
		expectedFormat = "jpeg";
	}
	else if(header == u"gif;base64"_s)
	{
		expectedFormat = "gif";
	}
	else if(header == u"webp;base64"_s)
	{
		expectedFormat = "webp";
	}
	else
	{
		return std::unexpected(u"invalid_source"_s);
	}

	const QStringView payloadView = QStringView(url).sliced(comma + 1);
	constexpr qsizetype MaxBase64Length = ((MaxLocalImageBytes + 2) / 3) * 4;
	if(payloadView.isEmpty() || payloadView.size() > MaxBase64Length)
	{
		return std::unexpected(payloadView.isEmpty() ? u"decode_failed"_s : u"limit_exceeded"_s);
	}
	for(qsizetype i = 0; i < payloadView.size(); ++i)
	{
		const char16_t u = payloadView.at(i).unicode();
		if(u > 0x7F)
		{
			return std::unexpected(u"decode_failed"_s);
		}
	}

	const QByteArray b64 = payloadView.toLatin1();
	QByteArray::FromBase64Result decoded = QByteArray::fromBase64Encoding(b64, QByteArray::AbortOnBase64DecodingErrors);
	if(!decoded)
	{
		return std::unexpected(u"decode_failed"_s);
	}
	if(decoded.decoded.size() > MaxLocalImageBytes)
	{
		return std::unexpected(u"limit_exceeded"_s);
	}
	const QByteArray actualFormat = refgui::session::previewFormat(decoded.decoded);
	if(actualFormat.isEmpty() || actualFormat != expectedFormat)
	{
		return std::unexpected(u"decode_failed"_s);
	}
	return ParsedDataUrl{actualFormat, std::move(decoded.decoded)};
}

QColor parseColorVariant(const QVariant& value)
{
	if(value.canConvert<QColor>())
	{
		const QColor color = value.value<QColor>();
		if(color.isValid())
		{
			return color;
		}
	}
	const QString str = value.toString().trimmed();
	if(!str.isEmpty())
	{
		const QColor color(str);
		if(color.isValid())
		{
			return color;
		}
	}
	return {};
}

bool sessionHasBoundStoredImage(const ChatSession& session, const QString& imageId)
{
	const QVariantList images = session.allImages();
	for(const QVariant& entry : images)
	{
		const QVariantMap map = entry.toMap();
		if(!map.value(u"preview"_s).toBool() && map.value(u"id"_s).toString() == imageId)
		{
			return true;
		}
	}
	return false;
}

} // namespace

ImageExport::ImageExport(Workspace& workspace,
                         ChatImageProvider& images,
                         refgui::mermaid::MermaidService& diagrams,
                         QObject* parent)
	: QObject(parent)
	, m_workspace(workspace)
	, m_images(images)
	, m_diagrams(diagrams)
{
	m_worker.setMaxThreadCount(1);
	m_diagramTimeout.setSingleShot(true);
	connect(&m_diagramTimeout, &QTimer::timeout, this, [this] {
		if(m_active && m_active->sourceKind == SourceKind::Diagram && !m_active->readyForSave && !m_active->writing)
		{
			failActive(m_active->serial, u"timeout"_s);
		}
	});

	connect(&m_workspace, &Workspace::sessionDropped, this, [this](ChatSession* session) {
		if(!m_active || m_active->sourceKind != SourceKind::SessionBitmap)
		{
			return;
		}
		if(session == nullptr || m_active->session == session || m_active->sessionId == session->sessionId())
		{
			invalidateSessionOp(u"expired"_s);
		}
	});

	connect(&m_workspace, &Workspace::sessionMessagesEvicted, this,
	        [this](const QString& sessionId, const QStringList& messageIds) {
		        if(!m_active || m_active->sourceKind != SourceKind::SessionBitmap)
		        {
			        return;
		        }
		        if(m_active->sessionId != sessionId)
		        {
			        return;
		        }
		        const QString msgId = m_active->imageId.section(u':', 0, -3);
		        if(messageIds.isEmpty() || messageIds.contains(msgId))
		        {
			        invalidateSessionOp(u"expired"_s);
		        }
	        });

	connect(&m_workspace, &Workspace::sessionPreviewPartsEvicted, this,
	        [this](const QString& sessionId, const QStringList& parts) {
		        if(!m_active || m_active->sourceKind != SourceKind::SessionBitmap || !m_active->preview)
		        {
			        return;
		        }
		        if(m_active->sessionId != sessionId)
		        {
			        return;
		        }
		        const QString part = m_active->imageId.section(u':', 0, -2);
		        if(parts.isEmpty() || parts.contains(part))
		        {
			        invalidateSessionOp(u"expired"_s);
		        }
	        });

	connect(&m_workspace, &Workspace::clearPreviewsRequested, this, [this](const QString& sessionId) {
		if(!m_active || m_active->sourceKind != SourceKind::SessionBitmap || !m_active->preview)
		{
			return;
		}
		if(sessionId.isEmpty() || m_active->sessionId == sessionId)
		{
			invalidateSessionOp(u"expired"_s);
		}
	});

	connect(&m_workspace, &Workspace::clearImageCacheRequested, this, [this] {
		if(!m_active || m_active->sourceKind != SourceKind::SessionBitmap)
		{
			return;
		}
		invalidateSessionOp(u"expired"_s);
	});
}

ImageExport::~ImageExport()
{
	m_alive->store(false, std::memory_order_release);
	clearActive();
	m_worker.waitForDone();
}

void ImageExport::prepare(QQuickItem* owner, const QVariantMap& source, bool saving)
{
	if(owner == nullptr)
	{
		return;
	}
	if(m_active.has_value())
	{
		emit failed(owner, u"busy"_s);
		return;
	}

	const QString sourceUrl = source.value(u"sourceUrl"_s).toString();
	const QString rawName = source.value(u"name"_s).toString();
	const QString preferredFormat = source.value(u"preferredFormat"_s).toString().trimmed().toLower();
	const QString sessionId = source.value(u"sessionId"_s).toString();
	const QString imageId = source.value(u"id"_s).toString();

	ActiveOp op;
	op.serial = ++m_serial;
	op.owner = owner;
	op.saving = saving;
	op.rawName = rawName;
	op.preferredFormat = preferredFormat;

	if(!sourceUrl.isEmpty())
	{
		if(sourceUrl.startsWith(u"image://mermaid/"_s))
		{
			const QString key = refgui::mermaid::MermaidService::keyForUrl(sourceUrl);
			if(!isValidDiagramKey(key))
			{
				emit failed(owner, u"invalid_source"_s);
				return;
			}
			op.sourceKind = SourceKind::Diagram;
			op.diagramUrl = sourceUrl;
			op.diagramKey = key;
			op.diagramBackground = parseColorVariant(source.value(u"background"_s));
		}
		else if(sourceUrl.startsWith(u"data:"_s, Qt::CaseInsensitive))
		{
			const auto decoded = decodeLocalDataUrl(sourceUrl);
			if(!decoded)
			{
				emit failed(owner, decoded.error());
				return;
			}
			op.sourceKind = SourceKind::LocalBitmap;
			PreparedImage prepared;
			prepared.isDiagram = false;
			prepared.format = decoded->format;
			prepared.bytes = decoded->bytes;
			prepared.suggestedBaseName = sanitizeBaseName(rawName, u"image"_s, false);

			const quint64 serial = op.serial;
			op.ownerDestroyedConn = connect(owner, &QObject::destroyed, this, [this, serial] {
				if(m_active && m_active->serial == serial && tryCancelActive())
				{
					clearActive();
				}
			});
			m_active = std::move(op);
			continueWithPrepared(serial, std::move(prepared));
			return;
		}
		else
		{
			emit failed(owner, u"invalid_source"_s);
			return;
		}
	}
	else if(!sessionId.isEmpty() && !imageId.isEmpty())
	{
		if(sessionId.contains(u'/') || sessionId.contains(u'?')
		   || imageId.contains(u'/') || imageId.contains(u'?'))
		{
			emit failed(owner, u"invalid_source"_s);
			return;
		}
		const bool preview = source.value(u"preview"_s).toBool();
		if(refgui::session::isPreviewId(imageId) != preview)
		{
			emit failed(owner, u"invalid_source"_s);
			return;
		}
		op.sourceKind = SourceKind::SessionBitmap;
		op.sessionId = sessionId;
		op.imageId = imageId;
		op.preview = preview;
		op.token = source.value(u"token"_s).toString();
		op.revision = source.value(u"revision"_s);
		op.viewTicket = source.value(u"viewTicket"_s).toString();
		op.inlineLink = source.value(u"inlineLink"_s).toString();
		op.inlineDocument = qobject_cast<MarkdownDocument*>(source.value(u"inlineDocument"_s).value<QObject*>());
		if(!op.inlineDocument && !op.inlineLink.isEmpty())
		{
			op.inlineDocument = owner->findChild<MarkdownDocument*>();
		}
		if(source.contains(u"cacheGeneration"_s))
		{
			op.expectedCacheGen = source.value(u"cacheGeneration"_s).toInt();
		}
		if(source.contains(u"sessionGeneration"_s))
		{
			op.expectedSessionGen = source.value(u"sessionGeneration"_s).toInt();
		}
		if(source.contains(u"messageGeneration"_s))
		{
			const qulonglong mg = source.value(u"messageGeneration"_s).toULongLong();
			if(mg > 0)
			{
				op.expectedMessageEpoch = static_cast<quint64>(mg);
			}
		}
	}
	else
	{
		emit failed(owner, u"invalid_source"_s);
		return;
	}

	const quint64 serial = op.serial;
	op.ownerDestroyedConn = connect(owner, &QObject::destroyed, this, [this, serial] {
		if(m_active && m_active->serial == serial && tryCancelActive())
		{
			clearActive();
		}
	});
	m_active = std::move(op);

	if(m_active->sourceKind == SourceKind::Diagram)
	{
		loadDiagram(m_active->diagramUrl, m_active->diagramBackground, serial);
	}
	else
	{
		loadOriginal(m_active->sessionId, m_active->imageId, serial);
	}
}

void ImageExport::save(QQuickItem* owner, const QUrl& file, int filterIndex)
{
	if(owner == nullptr)
	{
		return;
	}
	if(!m_active.has_value() || m_active->owner != owner || !m_active->readyForSave || m_active->writing)
	{
		emit failed(owner, u"expired"_s);
		return;
	}
	if(m_active->revoked || !m_active->prepared.has_value())
	{
		failActive(m_active->serial, u"expired"_s);
		return;
	}
	if(m_active->sourceKind == SourceKind::SessionBitmap && !verifySessionAuth(*m_active, false))
	{
		failActive(m_active->serial, u"expired"_s);
		return;
	}
	if(!file.isLocalFile())
	{
		failActive(m_active->serial, u"invalid_destination"_s);
		return;
	}
	const QString localPath = file.toLocalFile();
	if(localPath.isEmpty())
	{
		failActive(m_active->serial, u"invalid_destination"_s);
		return;
	}

	const PreparedImage& prepared = *m_active->prepared;
	const QString suffix = QFileInfo(localPath).suffix().toLower();
	if(suffix.isEmpty())
	{
		ExportFormat chosenFormat = ExportFormat::Png;
		if(prepared.isDiagram)
		{
			if(filterIndex >= 0 && filterIndex < prepared.filterFormats.size())
			{
				chosenFormat = prepared.filterFormats.at(filterIndex);
			}
			else if(!prepared.filterFormats.isEmpty())
			{
				chosenFormat = prepared.filterFormats.front();
			}
		}
		else
		{
			chosenFormat = prepared.filterFormats.isEmpty() ? ExportFormat::Png : prepared.filterFormats.front();
		}
		const QString ext = chosenFormat == ExportFormat::Svg
			? u"svg"_s
			: (prepared.isDiagram ? u"png"_s : defaultExtensionFor(prepared.format));
		const QString appendedPath = localPath + u'.' + ext;
		if(QFileInfo::exists(appendedPath))
		{
			// Do not bypass the native overwrite confirmation when appending a missing extension.
			emit saveReady(owner, QUrl::fromLocalFile(appendedPath), m_active->filters);
			return;
		}
	}
	else if(prepared.isDiagram)
	{
		if(suffix != u"png"_s && suffix != u"svg"_s)
		{
			failActive(m_active->serial, u"extension_mismatch"_s);
			return;
		}
	}
	else if(!suffixMatchesBitmapFormat(suffix, prepared.format))
	{
		failActive(m_active->serial, u"extension_mismatch"_s);
		return;
	}

	m_active->readyForSave = false;
	m_active->writing = true;
	const quint64 serial = m_active->serial;
	PreparedImage preparedCopy = *m_active->prepared;
	m_active->prepared.reset();
	const auto alive = m_alive;
	const auto cancelled = m_active->cancelled;
	const auto commitState = m_active->commitState;
	const std::function<void()> beforeCommitForTest = m_beforeCommitForTest;

	m_worker.start([this, alive, cancelled, commitState, serial,
	                preparedCopy = std::move(preparedCopy), file, filterIndex,
	                beforeCommitForTest] {
		if(!alive->load(std::memory_order_acquire) || cancelled->load(std::memory_order_acquire))
		{
			return;
		}
		bool scaled = false;
		const WriteResult written = writeImage(
			preparedCopy, file, filterIndex, cancelled, commitState, beforeCommitForTest, &scaled);
		if(!alive->load(std::memory_order_acquire)
		   || written.status == WriteStatus::Cancelled
		   || cancelled->load(std::memory_order_acquire))
		{
			return;
		}
		QMetaObject::invokeMethod(this, [this, serial, cancelled, written, scaled] {
			if(!m_active || m_active->serial != serial || cancelled->load(std::memory_order_acquire))
			{
				return;
			}
			const QPointer<QQuickItem> ownerItem = m_active->owner;
			clearActive();
			if(!ownerItem)
			{
				return;
			}
			if(written.status != WriteStatus::Written)
			{
				emit failed(ownerItem.data(), written.errorCode);
				return;
			}
			if(scaled)
			{
				emit notice(ownerItem.data(), u"scaled_limit"_s);
			}
			emit finished(ownerItem.data());
		}, Qt::QueuedConnection);
	});
}

void ImageExport::cancel(QQuickItem* owner)
{
	if(!m_active.has_value())
	{
		return;
	}
	if(owner != nullptr && m_active->owner != owner)
	{
		return;
	}
	if(!tryCancelActive())
	{
		return;
	}
	clearActive();
}

bool ImageExport::isCurrentOp(quint64 serial) const
{
	return m_active.has_value() && m_active->serial == serial && !m_active->revoked && !m_active->owner.isNull();
}

bool ImageExport::verifySessionAuth(ActiveOp& op, bool requireVisible) const
{
	if(!op.owner)
	{
		return false;
	}
	ChatSession* session = m_workspace.findSession(op.sessionId);
	if(session == nullptr)
	{
		return false;
	}
	if(op.session && op.session != session)
	{
		return false;
	}
	const int cacheGen = m_workspace.imageCacheGeneration();
	const int sessionGen = session->imageGeneration();
	if(op.expectedCacheGen.has_value() && *op.expectedCacheGen != cacheGen)
	{
		return false;
	}
	if(op.expectedSessionGen.has_value() && *op.expectedSessionGen != sessionGen)
	{
		return false;
	}
	if(op.session)
	{
		if(op.capturedCacheGen != cacheGen || op.capturedSessionGen != sessionGen)
		{
			return false;
		}
	}
	else
	{
		op.session = session;
		op.capturedCacheGen = cacheGen;
		op.capturedSessionGen = sessionGen;
	}

	if(op.preview)
	{
		if(!session->previewsReady())
		{
			return false;
		}
		if(!op.viewTicket.isEmpty())
		{
			if(requireVisible && !session->previewSelected(op.viewTicket, op.imageId))
			{
				return false;
			}
			return true;
		}
		if(op.inlineDocument && !op.inlineLink.isEmpty())
		{
			if(!requireVisible)
			{
				return true;
			}
			const QVariantMap current = op.inlineDocument->inlineImageForExport(op.inlineLink, op.owner.data());
			return !current.isEmpty()
				&& current.value(u"sessionId"_s).toString() == op.sessionId
				&& current.value(u"id"_s).toString() == op.imageId
				&& current.value(u"token"_s).toString() == op.token
				&& current.value(u"revision"_s) == op.revision;
		}
		return false;
	}

	const quint64 epoch = session->messageImageEpoch(op.imageId);
	if(epoch == 0)
	{
		return false;
	}
	if(op.expectedMessageEpoch.has_value() && *op.expectedMessageEpoch != epoch)
	{
		return false;
	}
	if(op.capturedMessageEpoch != 0 && op.capturedMessageEpoch != epoch)
	{
		return false;
	}
	op.capturedMessageEpoch = epoch;
	if(!sessionHasBoundStoredImage(*session, op.imageId))
	{
		return false;
	}
	if(requireVisible && previewVisibleRect(op.owner.data()).isEmpty())
	{
		return false;
	}
	return true;
}

void ImageExport::invalidateSessionOp(const QString& reasonCode)
{
	if(!m_active.has_value())
	{
		return;
	}
	if(m_active->readyForSave && !m_active->writing)
	{
		// Dialog is open: release snapshot immediately and reject if user later accepts.
		m_active->revoked = true;
		m_active->prepared.reset();
		return;
	}
	if(!tryCancelActive())
	{
		return;
	}
	failActive(m_active->serial, reasonCode);
}

bool ImageExport::tryCancelActive()
{
	if(!m_active.has_value())
	{
		return false;
	}
	if(!m_active->writing)
	{
		if(m_active->cancelled)
		{
			m_active->cancelled->store(true, std::memory_order_release);
		}
		if(m_active->commitState)
		{
			m_active->commitState->store(CommitState::Cancelled, std::memory_order_release);
		}
		return true;
	}
	CommitState expected = CommitState::Pending;
	const bool transitioned = m_active->commitState
		&& m_active->commitState->compare_exchange_strong(
			expected,
			CommitState::Cancelled,
			std::memory_order_acq_rel,
			std::memory_order_acquire);
	if(transitioned || expected == CommitState::Cancelled)
	{
		if(m_active->cancelled)
		{
			m_active->cancelled->store(true, std::memory_order_release);
		}
		return true;
	}
	return false;
}

void ImageExport::clearActive()
{
	m_diagramTimeout.stop();
	if(!m_active.has_value())
	{
		return;
	}
	if(m_active->cancelled)
	{
		m_active->cancelled->store(true, std::memory_order_release);
	}
	if(m_active->commitState)
	{
		CommitState expected = CommitState::Pending;
		m_active->commitState->compare_exchange_strong(
			expected,
			CommitState::Cancelled,
			std::memory_order_acq_rel,
			std::memory_order_acquire);
	}
	if(m_active->diagramConn)
	{
		disconnect(m_active->diagramConn);
	}
	if(m_active->ownerDestroyedConn)
	{
		disconnect(m_active->ownerDestroyedConn);
	}
	m_active.reset();
}

void ImageExport::failActive(quint64 serial, const QString& code)
{
	if(!m_active.has_value() || m_active->serial != serial)
	{
		return;
	}
	const QPointer<QQuickItem> ownerItem = m_active->owner;
	clearActive();
	if(ownerItem)
	{
		emit failed(ownerItem.data(), code);
	}
}

QCoro::Task<> ImageExport::loadOriginal(QString sid, QString id, quint64 serial)
{
	if(!isCurrentOp(serial) || !verifySessionAuth(*m_active, true))
	{
		failActive(serial, u"expired"_s);
		co_return;
	}

	std::optional<QByteArray> bytes = m_images.cachedOriginal(sid, id);
	if(!bytes.has_value())
	{
		ChatSession* session = m_active->session.data();
		if(session == nullptr)
		{
			failActive(serial, u"expired"_s);
			co_return;
		}
		const QPointer<ImageExport> self(this);
		const auto result = co_await session->fetchImage(id);
		if(!self)
		{
			co_return;
		}
		if(!isCurrentOp(serial) || !verifySessionAuth(*m_active, true))
		{
			failActive(serial, u"expired"_s);
			co_return;
		}
		if(!result)
		{
			const QString& errCode = result.error().code;
			QString mapped = u"expired"_s;
			if(errCode == u"preview_limit"_s)
			{
				mapped = u"limit_exceeded"_s;
			}
			else if(errCode == u"preview_invalid_image"_s || errCode == u"attachment_damaged"_s)
			{
				mapped = u"decode_failed"_s;
			}
			failActive(serial, mapped);
			co_return;
		}
		bytes = std::move(*result);
	}

	if(!isCurrentOp(serial))
	{
		co_return;
	}
	const qsizetype maxBytes = m_active->preview ? refgui::session::MaxPreviewBytes : MaxStoredImageBytes;
	if(bytes->isEmpty() || bytes->size() > maxBytes)
	{
		failActive(serial, bytes->isEmpty() ? u"decode_failed"_s : u"limit_exceeded"_s);
		co_return;
	}
	const QByteArray format = refgui::session::previewFormat(*bytes);
	if(format.isEmpty())
	{
		failActive(serial, u"decode_failed"_s);
		co_return;
	}

	PreparedImage prepared;
	prepared.isDiagram = false;
	prepared.format = format;
	prepared.bytes = std::move(*bytes);
	prepared.suggestedBaseName = sanitizeBaseName(m_active->rawName, u"image"_s, false);
	continueWithPrepared(serial, std::move(prepared));
}

void ImageExport::loadDiagram(QString url, QColor background, quint64 serial)
{
	if(!isCurrentOp(serial))
	{
		return;
	}
	const QString key = refgui::mermaid::MermaidService::keyForUrl(url);
	if(!isValidDiagramKey(key))
	{
		failActive(serial, u"invalid_source"_s);
		return;
	}
	const refgui::mermaid::DiagramKind kind = refgui::mermaid::MermaidService::kindForKey(key);

	if(const std::optional<refgui::mermaid::MermaidService::CachedEntry> cached = m_diagrams.lookupCachedByUrl(url))
	{
		if(!cached->ok || cached->svg.isEmpty())
		{
			failActive(serial, u"expired"_s);
			return;
		}
		processLoadedDiagram(serial, cached->svg, cached->logicalSize, kind, background);
		return;
	}

	// Listen before requesting so synchronous or queued completions cannot be missed.
	m_active->diagramConn = connect(
		&m_diagrams,
		&refgui::mermaid::MermaidService::diagramFinished,
		this,
		[this, serial, key, kind, background](const QString& finishedKey,
		                                      bool ok,
		                                      const QByteArray& svg,
		                                      const QSizeF& logicalSize,
		                                      const QString& error) {
			Q_UNUSED(error);
			if(!isCurrentOp(serial) || finishedKey != key)
			{
				return;
			}
			m_diagramTimeout.stop();
			if(m_active->diagramConn)
			{
				disconnect(m_active->diagramConn);
			}
			if(!ok || svg.isEmpty())
			{
				failActive(serial, u"expired"_s);
				return;
			}
			processLoadedDiagram(serial, svg, logicalSize, kind, background);
		});
	m_diagramTimeout.start(DiagramTimeoutMs);
	m_diagrams.requestRenderByUrl(url);
}

void ImageExport::processLoadedDiagram(quint64 serial,
                                       QByteArray svg,
                                       QSizeF logicalSize,
                                       refgui::mermaid::DiagramKind kind,
                                       QColor background)
{
	if(!isCurrentOp(serial))
	{
		return;
	}
	const QString baseName = sanitizeBaseName(m_active->rawName, u"diagram"_s, true);
	const auto alive = m_alive;
	const auto cancelled = m_active->cancelled;

	m_worker.start([this, alive, cancelled, serial, svg = std::move(svg), logicalSize, kind, background, baseName] {
		if(!alive->load(std::memory_order_acquire) || cancelled->load(std::memory_order_acquire))
		{
			return;
		}
		QByteArray safeSvg;
		if(kind == refgui::mermaid::DiagramKind::Mermaid)
		{
			const std::optional<QByteArray> validated = refgui::mermaid::safeMermaidExport(svg);
			if(!validated.has_value())
			{
				if(!alive->load(std::memory_order_acquire) || cancelled->load(std::memory_order_acquire))
				{
					return;
				}
				QMetaObject::invokeMethod(this, [this, serial] {
					failActive(serial, u"decode_failed"_s);
				}, Qt::QueuedConnection);
				return;
			}
			safeSvg = *validated;
		}
		else
		{
			// StaticSvg bytes come directly from prepareSvgPreview's sanitized output.
			safeSvg = svg;
		}

		PreparedImage prepared;
		prepared.isDiagram = true;
		prepared.format = "svg";
		prepared.bytes = std::move(safeSvg);
		prepared.logicalSize = logicalSize;
		prepared.diagramKind = kind;
		prepared.background = background;
		prepared.suggestedBaseName = baseName;

		if(!alive->load(std::memory_order_acquire) || cancelled->load(std::memory_order_acquire))
		{
			return;
		}
		QMetaObject::invokeMethod(this, [this, serial, prepared = std::move(prepared)]() mutable {
			continueWithPrepared(serial, std::move(prepared));
		}, Qt::QueuedConnection);
	});
}

void ImageExport::continueWithPrepared(quint64 serial, PreparedImage prepared)
{
	if(!isCurrentOp(serial))
	{
		return;
	}
	if(m_active->sourceKind == SourceKind::SessionBitmap && !verifySessionAuth(*m_active, true))
	{
		failActive(serial, u"expired"_s);
		return;
	}

	if(!m_active->saving)
	{
		copyPreparedToClipboard(serial, std::move(prepared));
		return;
	}

	QStringList filters;
	QString ext;
	if(prepared.isDiagram)
	{
		const bool preferSvg = m_active->preferredFormat == u"svg"_s;
		if(preferSvg)
		{
			filters = {tr("SVG image (*.svg)"), tr("PNG image (*.png)")};
			prepared.filterFormats = {ExportFormat::Svg, ExportFormat::Png};
			ext = u"svg"_s;
		}
		else
		{
			filters = {tr("PNG image (*.png)"), tr("SVG image (*.svg)")};
			prepared.filterFormats = {ExportFormat::Png, ExportFormat::Svg};
			ext = u"png"_s;
		}
	}
	else
	{
		ext = defaultExtensionFor(prepared.format);
		if(prepared.format == "png")
		{
			filters = {tr("PNG image (*.png)")};
			prepared.filterFormats = {ExportFormat::Png};
		}
		else if(prepared.format == "jpeg")
		{
			filters = {tr("JPEG image (*.jpg *.jpeg)")};
			prepared.filterFormats = {ExportFormat::Jpeg};
		}
		else if(prepared.format == "gif")
		{
			filters = {tr("GIF image (*.gif)")};
			prepared.filterFormats = {ExportFormat::Gif};
		}
		else if(prepared.format == "webp")
		{
			filters = {tr("WebP image (*.webp)")};
			prepared.filterFormats = {ExportFormat::Webp};
		}
		else
		{
			failActive(serial, u"decode_failed"_s);
			return;
		}
	}

	const QString suggestedFile = QDir(suggestedDirectory()).filePath(prepared.suggestedBaseName + u'.' + ext);
	m_active->prepared = std::move(prepared);
	m_active->filters = filters;
	m_active->readyForSave = true;
	emit saveReady(m_active->owner.data(), QUrl::fromLocalFile(suggestedFile), filters);
}

void ImageExport::copyPreparedToClipboard(quint64 serial, PreparedImage prepared)
{
	const auto alive = m_alive;
	const auto cancelled = m_active->cancelled;
	m_worker.start([this, alive, cancelled, serial, prepared = std::move(prepared)] {
		if(!alive->load(std::memory_order_acquire) || cancelled->load(std::memory_order_acquire))
		{
			return;
		}
		bool scaled = false;
		const std::expected<QImage, QString> raster = rasterForCopy(prepared, &scaled);
		if(!alive->load(std::memory_order_acquire) || cancelled->load(std::memory_order_acquire))
		{
			return;
		}
		QMetaObject::invokeMethod(this, [this, serial, cancelled, raster, scaled] {
			if(cancelled->load(std::memory_order_acquire) || !isCurrentOp(serial))
			{
				return;
			}
			if(m_active->sourceKind == SourceKind::SessionBitmap && !verifySessionAuth(*m_active, true))
			{
				failActive(serial, u"expired"_s);
				return;
			}
			if(!raster)
			{
				failActive(serial, raster.error());
				return;
			}
			if(raster->isNull())
			{
				failActive(serial, u"decode_failed"_s);
				return;
			}
			QClipboard* clipboard = QGuiApplication::clipboard();
			if(clipboard == nullptr)
			{
				failActive(serial, u"clipboard_unavailable"_s);
				return;
			}
			const QPointer<QQuickItem> ownerItem = m_active->owner;
			clipboard->setImage(*raster);
			clearActive();
			if(ownerItem)
			{
				if(scaled)
				{
					emit notice(ownerItem.data(), u"scaled_limit"_s);
				}
				emit finished(ownerItem.data());
			}
		}, Qt::QueuedConnection);
	});
}

std::expected<QImage, QString> ImageExport::rasterForCopy(const PreparedImage& prepared, bool* scaledOut)
{
	if(scaledOut != nullptr)
	{
		*scaledOut = false;
	}
	if(prepared.bytes.isEmpty())
	{
		return std::unexpected(u"decode_failed"_s);
	}

	if(!prepared.isDiagram)
	{
		if(prepared.format != "png" && prepared.format != "jpeg"
		   && prepared.format != "gif" && prepared.format != "webp")
		{
			return std::unexpected(u"decode_failed"_s);
		}
		QByteArray dataCopy = prepared.bytes;
		QBuffer buffer(&dataCopy);
		if(!buffer.open(QIODevice::ReadOnly))
		{
			return std::unexpected(u"decode_failed"_s);
		}
		QImageReader reader(&buffer);
		reader.setAutoDetectImageFormat(false);
		reader.setFormat(prepared.format);
		reader.setAutoTransform(true);

		const QSize declaredSize = reader.size();
		if(declaredSize.isValid())
		{
			if(declaredSize.width() <= 0 || declaredSize.height() <= 0)
			{
				return std::unexpected(u"decode_failed"_s);
			}
			const qint64 pixels = static_cast<qint64>(declaredSize.width()) * static_cast<qint64>(declaredSize.height());
			if(pixels > MaxDecodePixels)
			{
				return std::unexpected(u"limit_exceeded"_s);
			}
		}

		QImage image = reader.read();
		if(image.isNull() || image.width() <= 0 || image.height() <= 0)
		{
			return std::unexpected(u"decode_failed"_s);
		}
		const qint64 actualPixels = static_cast<qint64>(image.width()) * static_cast<qint64>(image.height());
		if(actualPixels > MaxDecodePixels)
		{
			return std::unexpected(u"limit_exceeded"_s);
		}
		image.setDevicePixelRatio(1.0);
		return image;
	}

	if(prepared.logicalSize.isValid() && !prepared.logicalSize.isEmpty())
	{
		const double targetW = prepared.logicalSize.width() * DiagramExportScale;
		const double targetH = prepared.logicalSize.height() * DiagramExportScale;
		if(!std::isfinite(targetW) || !std::isfinite(targetH) || targetW <= 0.0 || targetH <= 0.0)
		{
			return std::unexpected(u"decode_failed"_s);
		}
		if(scaledOut != nullptr && (targetW > MaxRasterEdge || targetH > MaxRasterEdge))
		{
			*scaledOut = true;
		}
	}

	QString rasterError;
	QImage image = refgui::mermaid::rasterizeMermaidSvg(
		prepared.bytes,
		prepared.logicalSize,
		DiagramExportScale,
		QSize{},
		&rasterError,
		prepared.diagramKind);
	if(image.isNull() || image.width() <= 0 || image.height() <= 0)
	{
		return std::unexpected(u"decode_failed"_s);
	}
	image.setDevicePixelRatio(1.0);
	if(prepared.background.isValid() && prepared.background.alpha() > 0)
	{
		QPainter painter(&image);
		if(!painter.isActive())
		{
			return std::unexpected(u"decode_failed"_s);
		}
		painter.setCompositionMode(QPainter::CompositionMode_DestinationOver);
		painter.fillRect(image.rect(), prepared.background);
		painter.end();
	}
	return image;
}

ImageExport::WriteResult ImageExport::writeImage(const PreparedImage& prepared,
                                                 const QUrl& file,
                                                 int filterIndex,
                                                 const std::shared_ptr<std::atomic_bool>& cancelled,
                                                 const std::shared_ptr<std::atomic<CommitState>>& commitState,
                                                 const std::function<void()>& beforeCommitForTest,
                                                 bool* scaledOut)
{
	if(scaledOut != nullptr)
	{
		*scaledOut = false;
	}
	const auto isCancelled = [&cancelled, &commitState] {
		return (cancelled != nullptr && cancelled->load(std::memory_order_acquire))
			|| (commitState != nullptr && commitState->load(std::memory_order_acquire) == CommitState::Cancelled);
	};
	if(isCancelled())
	{
		return WriteResult{WriteStatus::Cancelled, {}};
	}
	if(!file.isLocalFile())
	{
		return WriteResult{WriteStatus::Failed, u"invalid_destination"_s};
	}
	QString targetPath = file.toLocalFile();
	if(targetPath.isEmpty())
	{
		return WriteResult{WriteStatus::Failed, u"invalid_destination"_s};
	}

	const QString suffix = QFileInfo(targetPath).suffix().toLower();
	bool writeSvg = false;
	if(prepared.isDiagram)
	{
		if(suffix.isEmpty())
		{
			ExportFormat chosen = ExportFormat::Png;
			if(filterIndex >= 0 && filterIndex < prepared.filterFormats.size())
			{
				chosen = prepared.filterFormats.at(filterIndex);
			}
			else if(!prepared.filterFormats.isEmpty())
			{
				chosen = prepared.filterFormats.front();
			}
			writeSvg = (chosen == ExportFormat::Svg);
			targetPath += writeSvg ? u".svg"_s : u".png"_s;
		}
		else if(suffix == u"svg"_s)
		{
			writeSvg = true;
		}
		else if(suffix == u"png"_s)
		{
			writeSvg = false;
		}
		else
		{
			return WriteResult{WriteStatus::Failed, u"extension_mismatch"_s};
		}
	}
	else
	{
		if(suffix.isEmpty())
		{
			targetPath += u'.' + defaultExtensionFor(prepared.format);
		}
		else if(!suffixMatchesBitmapFormat(suffix, prepared.format))
		{
			return WriteResult{WriteStatus::Failed, u"extension_mismatch"_s};
		}
	}

	QByteArray payload;
	if(!prepared.isDiagram || writeSvg)
	{
		payload = prepared.bytes;
	}
	else
	{
		if(isCancelled())
		{
			return WriteResult{WriteStatus::Cancelled, {}};
		}
		const std::expected<QImage, QString> raster = rasterForCopy(prepared, scaledOut);
		if(isCancelled())
		{
			return WriteResult{WriteStatus::Cancelled, {}};
		}
		if(!raster)
		{
			return WriteResult{WriteStatus::Failed, raster.error()};
		}
		QBuffer pngBuffer(&payload);
		if(!pngBuffer.open(QIODevice::WriteOnly))
		{
			return WriteResult{WriteStatus::Failed, u"write_failed"_s};
		}
		QImageWriter writer(&pngBuffer, "png");
		if(!writer.write(*raster) || payload.isEmpty())
		{
			return WriteResult{WriteStatus::Failed, u"write_failed"_s};
		}
	}

	if(isCancelled())
	{
		return WriteResult{WriteStatus::Cancelled, {}};
	}
	QSaveFile out(targetPath);
	out.setDirectWriteFallback(false);
	if(!out.open(QIODevice::WriteOnly))
	{
		return WriteResult{WriteStatus::Failed, u"write_failed"_s};
	}
	if(isCancelled())
	{
		out.cancelWriting();
		return WriteResult{WriteStatus::Cancelled, {}};
	}
	const qint64 written = out.write(payload);
	if(written != static_cast<qint64>(payload.size()))
	{
		out.cancelWriting();
		return WriteResult{WriteStatus::Failed, u"write_failed"_s};
	}
	if(beforeCommitForTest)
	{
		beforeCommitForTest();
	}
	if(isCancelled())
	{
		out.cancelWriting();
		return WriteResult{WriteStatus::Cancelled, {}};
	}
	if(commitState != nullptr)
	{
		CommitState expected = CommitState::Pending;
		if(!commitState->compare_exchange_strong(
			   expected,
			   CommitState::Committing,
			   std::memory_order_acq_rel,
			   std::memory_order_acquire))
		{
			out.cancelWriting();
			return WriteResult{WriteStatus::Cancelled, {}};
		}
	}
	if(!out.commit())
	{
		out.cancelWriting();
		return WriteResult{WriteStatus::Failed, u"write_failed"_s};
	}
	return WriteResult{WriteStatus::Written, {}};
}
