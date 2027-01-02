#pragma once

#include "session/markdown_importer.h"

#include <QByteArray>
#include <QColor>
#include <QHash>
#include <QList>
#include <QObject>
#include <QPointer>
#include <QPointF>
#include <QQmlParserStatus>
#include <QQuickTextDocument>
#include <QQuickItem>
#include <QQuickImageResponse>
#include <QVariantMap>
#include <QSet>
#include <QSizeF>
#include <QString>
#include <QTextBlock>
#include <QTextCursor>
#include <QTextDocument>
#include <QTimer>
#include <QtQmlIntegration>
#include <QtTypes>

#include <utility>

namespace refgui::math
{
class MathService;
}

class MarkdownDocument : public QObject, public QQmlParserStatus
{
	Q_OBJECT
	Q_INTERFACES(QQmlParserStatus)
	QML_ELEMENT
	Q_PROPERTY(QQuickTextDocument* document READ document WRITE setDocument NOTIFY documentChanged FINAL)
	Q_PROPERTY(bool enabled READ isEnabled WRITE setEnabled NOTIFY enabledChanged FINAL)
	Q_PROPERTY(QString source READ source WRITE setSource NOTIFY sourceChanged FINAL)
	Q_PROPERTY(bool streaming READ isStreaming WRITE setStreaming NOTIFY streamingChanged FINAL)
	Q_PROPERTY(QColor linkColor READ linkColor WRITE setLinkColor NOTIFY linkColorChanged FINAL)
	Q_PROPERTY(QColor codeBackground READ codeBackground WRITE setCodeBackground NOTIFY codeBackgroundChanged FINAL)
	Q_PROPERTY(QColor markBackground READ markBackground WRITE setMarkBackground NOTIFY markBackgroundChanged FINAL)
	Q_PROPERTY(QColor quoteColor READ quoteColor WRITE setQuoteColor NOTIFY quoteColorChanged FINAL)
	Q_PROPERTY(QString monoFamily READ monoFamily WRITE setMonoFamily NOTIFY monoFamilyChanged FINAL)
	Q_PROPERTY(QColor textColor READ textColor WRITE setTextColor NOTIFY textColorChanged FINAL)
	Q_PROPERTY(qreal fontSize READ fontSize WRITE setFontSize NOTIFY fontSizeChanged FINAL)
	Q_PROPERTY(qreal devicePixelRatio READ devicePixelRatio WRITE setDevicePixelRatio NOTIFY devicePixelRatioChanged FINAL)
	Q_PROPERTY(QVariantMap imageContext READ imageContext WRITE setImageContext NOTIFY imageContextChanged FINAL)
	Q_PROPERTY(QVariantList imageActions READ imageActions NOTIFY imageActionsChanged FINAL)
	Q_PROPERTY(QVariantList taskDecorations READ taskDecorations NOTIFY taskDecorationsChanged FINAL)
	Q_PROPERTY(QVariantList codeBlocks READ codeBlocks NOTIFY codeBlocksChanged FINAL)
	Q_PROPERTY(bool previewsPending READ previewsPending NOTIFY imageActionsChanged FINAL)
	Q_PROPERTY(QObject* mathService READ mathService WRITE setMathService NOTIFY mathServiceChanged FINAL)

public:
	explicit MarkdownDocument(QObject* parent = nullptr);
	~MarkdownDocument() override;

	void classBegin() override {}
	void componentComplete() override;

	QQuickTextDocument* document() const { return m_document; }
	void setDocument(QQuickTextDocument* document);

	bool isEnabled() const { return m_enabled; }
	void setEnabled(bool enabled);

	QString source() const { return m_source; }
	void setSource(const QString& source);

	bool isStreaming() const { return m_streaming; }
	void setStreaming(bool streaming);

	QColor linkColor() const { return m_linkColor; }
	void setLinkColor(const QColor& color);

	QColor codeBackground() const { return m_codeBackground; }
	void setCodeBackground(const QColor& color);

	QColor markBackground() const { return m_markBackground; }
	void setMarkBackground(const QColor& color);

	QColor quoteColor() const { return m_quoteColor; }
	void setQuoteColor(const QColor& color);

	QString monoFamily() const { return m_monoFamily; }
	void setMonoFamily(const QString& family);

	QColor textColor() const { return m_textColor; }
	void setTextColor(const QColor& color);

	qreal fontSize() const { return m_fontSize; }
	void setFontSize(qreal fontSize);

	qreal devicePixelRatio() const { return m_devicePixelRatio; }
	void setDevicePixelRatio(qreal dpr);

	QObject* mathService() const;
	void setMathService(QObject* service);

	QVariantMap imageContext() const { return m_imageContext; }
	void setImageContext(const QVariantMap& context);
	QVariantList imageActions() const;
	QVariantList taskDecorations() const { return m_taskDecorations; }
	QVariantList codeBlocks() const;
	Q_INVOKABLE void setCodeHeight(int id, qreal height);
	bool previewsPending() const;
	Q_INVOKABLE void updateImageVisibility(QQuickItem* item);
	Q_INVOKABLE void resizeImages(qreal width);
	Q_INVOKABLE bool activateInlineImage(const QString& link);
	Q_INVOKABLE QString inlineImageTip(const QString& link) const;
	Q_INVOKABLE QVariantMap inlineImageForExport(const QString& link, QQuickItem* view) const;
	Q_INVOKABLE QString copyText(int start, int end) const;
	Q_INVOKABLE void previewRetrying(const QString& id);
	Q_INVOKABLE void trackPosition(int position);
	Q_INVOKABLE int trackedPosition() const { return m_readingCursor.position(); }

signals:
	void imageContextChanged();
	void imageActionsChanged();
	void taskDecorationsChanged();
	void codeBlocksChanged();
	void imageLayoutChanging();
	void imageLayoutChanged();
	void imageActivated(const QVariantMap& picture);
	void previewImagesChanged(const QVariantList& entries);
	void openLink(const QString& address);
	void copyAddress(const QString& address);
	void documentChanged();
	void enabledChanged();
	void sourceChanged();
	void streamingChanged();
	void linkColorChanged();
	void codeBackgroundChanged();
	void markBackgroundChanged();
	void quoteColorChanged();
	void monoFamilyChanged();
	void textColorChanged();
	void fontSizeChanged();
	void devicePixelRatioChanged();
	void mathServiceChanged();

private:
	struct MathSpan
	{
		QString tex;
		QTextCursor cursor;
		QString currentKey;
		QString appliedResName;
		bool replaced = false;
	};

	struct InlineImageSpan
	{
		refgui::session::InlineImageAnchor anchor;
		QVariantMap picture;
		QString id;
		QString link;
		QTextCursor cursor;
		QImage thumbnail;
		QString error;
		QVariantList actions;
		bool visible = false;
		bool retry = false;
	};

	enum class PendingUpdate
	{
		None,
		Math,
		Incremental,
		Full,
	};

	struct CodeSpan
	{
		int id = 0;
		QTextCursor cursor;
		QString text;
		qreal appliedHeight = -1.0;
	};

	void scheduleUpdate(PendingUpdate kind);
	void flushUpdate();
	bool applyCodeHeight(CodeSpan& span, qreal height);
	void restorePreservedCodeHeights(const QList<std::pair<qsizetype, qreal>>& pending);
	void appendCodeBlocks(const refgui::session::ImportResult& result,
	                      QList<CodeSpan>* preserved = nullptr,
	                      qsizetype* preservedCursor = nullptr,
	                      QList<std::pair<qsizetype, qreal>>* pendingHeights = nullptr);
	void refreshTaskBlocks(int fromBlockNumber);
	void scheduleTaskLayout();
	void refreshTaskLayout();
	void resetImages();
	void prepareImages(refgui::session::ImportResult& result);
	QString errorLabel(const QString& code) const;
	void writeImage(InlineImageSpan& span);
	void requestInlineImages(QQuickItem* item);
	void applyInlineImage(const QString& id, const QImage& image, const QString& error);
	void cancelResponse(const QString& id);
	void resetImportState();
	void fullImport();
	void update();
	void renderPendingMath();
	void renderMathSpans(QList<MathSpan>& spans, const QString& fgHex, QSet<QString>& requestedKeys);
	void applySpanImage(MathSpan& span, const QString& key, const QByteArray& svg, const QSizeF& logicalSize);
	void onFormulaFinished(const QString& key, bool ok, const QByteArray& svg, const QSizeF& logicalSize, const QString& error);

	refgui::session::MarkdownStyle currentStyle() const;
	QList<MathSpan> makeMathSpans(const QList<refgui::session::InlineMathAnchor>& anchors) const;
	QString effectiveFgHex() const;

	QPointer<QQuickTextDocument> m_document;
	QPointer<QTextDocument> m_textDocument;
	bool m_enabled = false;
	QString m_source;
	bool m_streaming = false;
	QColor m_linkColor;
	QColor m_codeBackground;
	QColor m_markBackground;
	QColor m_quoteColor;
	QString m_monoFamily;
	QColor m_textColor;
	qreal m_fontSize = 15.0;
	qreal m_devicePixelRatio = 1.0;
	QPointer<refgui::math::MathService> m_mathService;

	QTimer m_updateTimer;
	PendingUpdate m_pendingUpdate = PendingUpdate::None;
	bool m_hasImported = false;
	QString m_importedSource;
	refgui::session::MarkdownStyle m_importedStyle;
	bool m_importedPreview = false;
	QVariantMap m_importedImageContext;
	qreal m_importedImageDpr = 1.0;
	bool m_importedResolvedRefs = false;
	qsizetype m_committedOffset = 0;
	int m_tailBlockNumber = 0;
	refgui::session::ImportContext m_context;
	QList<MathSpan> m_committedMath;
	QList<MathSpan> m_tailMath;
	QTimer m_layoutTimer;
	QList<QTextBlock> m_taskBlocks;
	QList<QPointF> m_taskOrigins;
	QVariantList m_taskDecorations;
	QList<CodeSpan> m_code;
	QHash<int, qsizetype> m_codeIndexById;
	QList<QPointF> m_codeOrigins;
	QVariantList m_publishedCode;
	mutable QVariantList m_codeModel;
	mutable bool m_codeModelDirty = false;
	bool m_updatingCodeHeight = false;
	int m_nextCodeId = 1;
	bool m_completed = false;
	QVariantMap m_imageContext;
	QTextCursor m_readingCursor;
	QList<InlineImageSpan> m_images;
	QHash<QString, QQuickImageResponse*> m_responses;
	qreal m_columnWidth = 0;
};
