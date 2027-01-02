#pragma once

#include "mermaid/mermaid_renderer.h"

#include <QByteArray>
#include <QColor>
#include <QCoroTask>
#include <QImage>
#include <QList>
#include <QMetaObject>
#include <QObject>
#include <QPointer>
#include <QQuickItem>
#include <QSizeF>
#include <QString>
#include <QStringList>
#include <QThreadPool>
#include <QTimer>
#include <QUrl>
#include <QVariant>
#include <QVariantMap>

#include <atomic>
#include <expected>
#include <functional>
#include <memory>
#include <optional>

class ChatImageProvider;
class ChatSession;
class MarkdownDocument;
class Workspace;

namespace refgui::mermaid
{
class MermaidService;
}

// Handles authorized image/diagram clipboard copy and atomic file save off the GUI thread.
// Exposed to QML as context property `ImageExport`.
class ImageExport : public QObject
{
	Q_OBJECT

public:
	ImageExport(Workspace& workspace,
	            ChatImageProvider& images,
	            refgui::mermaid::MermaidService& diagrams,
	            QObject* parent = nullptr);
	~ImageExport() override;

	Q_INVOKABLE void prepare(QQuickItem* owner, const QVariantMap& source, bool saving);
	Q_INVOKABLE void save(QQuickItem* owner, const QUrl& file, int filterIndex);
	Q_INVOKABLE void cancel(QQuickItem* owner);

signals:
	void saveReady(QQuickItem* owner, const QUrl& suggestedFile, const QStringList& filters);
	void failed(QQuickItem* owner, const QString& code);
	void finished(QQuickItem* owner);
	void notice(QQuickItem* owner, const QString& code);

private:
	friend class TestMainWindow;

	enum class SourceKind
	{
		SessionBitmap,
		LocalBitmap,
		Diagram,
	};

	enum class ExportFormat
	{
		Png,
		Jpeg,
		Gif,
		Webp,
		Svg,
	};

	enum class CommitState : int
	{
		Pending = 0,
		Cancelled = 1,
		Committing = 2,
	};

	enum class WriteStatus
	{
		Written,
		Cancelled,
		Failed,
	};

	struct WriteResult
	{
		WriteStatus status = WriteStatus::Failed;
		QString errorCode;
	};

	struct PreparedImage
	{
		bool isDiagram = false;
		QByteArray format; // "png", "jpeg", "gif", "webp", or "svg"
		QByteArray bytes;
		QSizeF logicalSize;
		refgui::mermaid::DiagramKind diagramKind = refgui::mermaid::DiagramKind::Mermaid;
		QColor background;
		QString suggestedBaseName;
		QList<ExportFormat> filterFormats;
	};

	struct ActiveOp
	{
		quint64 serial = 0;
		QPointer<QQuickItem> owner;
		SourceKind sourceKind = SourceKind::LocalBitmap;
		bool saving = false;
		bool readyForSave = false;
		bool writing = false;
		bool revoked = false;
		std::shared_ptr<std::atomic_bool> cancelled = std::make_shared<std::atomic_bool>(false);
		std::shared_ptr<std::atomic<CommitState>> commitState = std::make_shared<std::atomic<CommitState>>(CommitState::Pending);
		QString rawName;
		QString preferredFormat;

		// Session bitmap state.
		QString sessionId;
		QString imageId;
		QPointer<ChatSession> session;
		bool preview = false;
		QString token;
		QVariant revision;
		QString viewTicket;
		QString inlineLink;
		QPointer<MarkdownDocument> inlineDocument;
		std::optional<int> expectedCacheGen;
		std::optional<int> expectedSessionGen;
		std::optional<quint64> expectedMessageEpoch;
		int capturedCacheGen = 0;
		int capturedSessionGen = 0;
		quint64 capturedMessageEpoch = 0;

		// Diagram state.
		QString diagramUrl;
		QString diagramKey;
		QColor diagramBackground;
		QMetaObject::Connection diagramConn;

		QMetaObject::Connection ownerDestroyedConn;
		std::optional<PreparedImage> prepared;
		QStringList filters;
	};

	QCoro::Task<> loadOriginal(QString sid, QString id, quint64 serial);
	void loadDiagram(QString url, QColor background, quint64 serial);
	void processLoadedDiagram(quint64 serial,
	                          QByteArray svg,
	                          QSizeF logicalSize,
	                          refgui::mermaid::DiagramKind kind,
	                          QColor background);
	void continueWithPrepared(quint64 serial, PreparedImage prepared);
	void copyPreparedToClipboard(quint64 serial, PreparedImage prepared);

	bool isCurrentOp(quint64 serial) const;
	bool verifySessionAuth(ActiveOp& op, bool requireVisible) const;
	void invalidateSessionOp(const QString& reasonCode);
	bool tryCancelActive();
	void clearActive();
	void failActive(quint64 serial, const QString& code);

	static std::expected<QImage, QString> rasterForCopy(const PreparedImage& prepared, bool* scaledOut = nullptr);
	static WriteResult writeImage(const PreparedImage& prepared,
	                              const QUrl& file,
	                              int filterIndex,
	                              const std::shared_ptr<std::atomic_bool>& cancelled,
	                              const std::shared_ptr<std::atomic<CommitState>>& commitState,
	                              const std::function<void()>& beforeCommitForTest = {},
	                              bool* scaledOut = nullptr);

	Workspace& m_workspace;
	ChatImageProvider& m_images;
	refgui::mermaid::MermaidService& m_diagrams;
	QThreadPool m_worker;
	std::shared_ptr<std::atomic_bool> m_alive = std::make_shared<std::atomic_bool>(true);
	QTimer m_diagramTimeout;
	quint64 m_serial = 0;
	std::optional<ActiveOp> m_active;
	std::function<void()> m_beforeCommitForTest;
};
