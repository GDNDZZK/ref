#pragma once

#include <QColor>
#include <QList>
#include <QObject>
#include <QPointer>
#include <QQuickTextDocument>
#include <QSizeF>
#include <QString>
#include <QTextCursor>
#include <QTimer>
#include <QtQmlIntegration>

class QTextDocument;

namespace refgui::math
{
class MathService;
}

// Replaces inline LaTeX Unicode fallbacks in a ProseText QTextDocument with math-axis-aligned
// SVG images once streaming finishes, falling back cleanly to Unicode on failure or absence
// of the MathJax worker.
class InlineMathDecorator : public QObject
{
	Q_OBJECT
	QML_ELEMENT
	Q_PROPERTY(QQuickTextDocument* document READ document WRITE setDocument NOTIFY documentChanged FINAL)
	Q_PROPERTY(QString sourceMarkdown READ sourceMarkdown WRITE setSourceMarkdown NOTIFY sourceMarkdownChanged FINAL)
	Q_PROPERTY(QObject* mathService READ mathService WRITE setMathService NOTIFY mathServiceChanged FINAL)
	Q_PROPERTY(QColor color READ color WRITE setColor NOTIFY colorChanged FINAL)
	Q_PROPERTY(qreal fontSize READ fontSize WRITE setFontSize NOTIFY fontSizeChanged FINAL)
	Q_PROPERTY(bool streaming READ isStreaming WRITE setStreaming NOTIFY streamingChanged FINAL)
	Q_PROPERTY(qreal devicePixelRatio READ devicePixelRatio WRITE setDevicePixelRatio NOTIFY devicePixelRatioChanged FINAL)

public:
	explicit InlineMathDecorator(QObject* parent = nullptr);
	~InlineMathDecorator() override;

	QQuickTextDocument* document() const { return m_document; }
	void setDocument(QQuickTextDocument* document);

	QString sourceMarkdown() const { return m_sourceMarkdown; }
	void setSourceMarkdown(const QString& markdown);

	QObject* mathService() const { return m_rawMathService; }
	void setMathService(QObject* service);

	QColor color() const { return m_color; }
	void setColor(const QColor& color);

	qreal fontSize() const { return m_fontSize; }
	void setFontSize(qreal fontSize);

	bool isStreaming() const { return m_streaming; }
	void setStreaming(bool streaming);

	qreal devicePixelRatio() const { return m_devicePixelRatio; }
	void setDevicePixelRatio(qreal dpr);

signals:
	void documentChanged();
	void sourceMarkdownChanged();
	void mathServiceChanged();
	void colorChanged();
	void fontSizeChanged();
	void streamingChanged();
	void devicePixelRatioChanged();

private:
	struct ManagedSpan
	{
		QString tex;
		QString currentKey;
		QString appliedResName;
		QTextCursor cursor;
		bool replaced = false;
	};

	void scheduleRebuild();
	void rebuildAndRender();
	void requestOrApplyAllSpans();
	void applySpanImage(qsizetype index, const QString& key, const QByteArray& svg, const QSizeF& logicalSize);
	void onDocumentContentsChange(int position, int charsRemoved, int charsAdded);
	void onFormulaFinished(const QString& key, bool ok, const QByteArray& svg, const QSizeF& logicalSize, const QString& error);

	QString effectiveFgHex() const;
	qreal effectiveFontSize() const;
	qreal effectiveDpr() const;

	QPointer<QQuickTextDocument> m_document;
	QPointer<QTextDocument> m_textDocument;
	QString m_sourceMarkdown;
	QPointer<QObject> m_rawMathService;
	QPointer<refgui::math::MathService> m_mathService;
	QColor m_color;
	qreal m_fontSize = 15.0;
	bool m_streaming = false;
	qreal m_devicePixelRatio = 1.0;
	QTimer m_refreshTimer;
	QList<ManagedSpan> m_spans;
	bool m_needsRescan = false;
	bool m_applying = false;
};
