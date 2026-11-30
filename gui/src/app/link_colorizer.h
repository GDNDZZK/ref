#pragma once

#include <QColor>
#include <QList>
#include <QObject>
#include <QPair>
#include <QPointer>
#include <QQuickTextDocument>
#include <QSyntaxHighlighter>
#include <QTimer>
#include <QVariantList>
#include <QtQmlIntegration>
// Colours the links of a document. Qt's Markdown reader gives each link the application palette's
// link colour (pure blue) when it reads the text; a highlighter's colour wins over it and can change.
class LinkHighlighter : public QSyntaxHighlighter
{
public:
	LinkHighlighter(QTextDocument* document, const QColor& color, bool streaming = false);
	~LinkHighlighter() override;
	void setColor(const QColor& color);
	void setStreaming(bool streaming);
	void setHighlightImageTokens(bool enabled);
	void setCommandSpans(QList<QPair<int, int>> spans);

protected:
	void highlightBlock(const QString& text) override;

private:
	static constexpr int StreamingThrottleMs = 180;

	void scheduleRehighlight();
	void runRehighlight();

	QTimer m_timer;
	QColor m_color;
	bool m_streaming = false;
	bool m_highlightImageTokens = false;
	QList<QPair<int, int>> m_commandSpans;
	bool m_highlighting = false;
};

// LinkHighlighter for a TextEdit: `LinkColorizer { document: edit.textDocument; color: ... }`.
class LinkColorizer : public QObject
{
	Q_OBJECT
	QML_ELEMENT
	Q_PROPERTY(QQuickTextDocument* document READ document WRITE setDocument NOTIFY documentChanged FINAL)
	Q_PROPERTY(QColor color READ color WRITE setColor NOTIFY colorChanged FINAL)
	Q_PROPERTY(bool streaming READ isStreaming WRITE setStreaming NOTIFY streamingChanged FINAL)
	Q_PROPERTY(bool highlightImageTokens READ highlightImageTokens WRITE setHighlightImageTokens NOTIFY highlightImageTokensChanged FINAL)
	Q_PROPERTY(QVariantList commandSpans READ commandSpans WRITE setCommandSpans NOTIFY commandSpansChanged FINAL)
public:
	explicit LinkColorizer(QObject* parent = nullptr);

	QQuickTextDocument* document() const { return m_document; }
	void setDocument(QQuickTextDocument* document);
	QColor color() const { return m_color; }
	void setColor(const QColor& color);
	bool isStreaming() const { return m_streaming; }
	void setStreaming(bool streaming);
	bool highlightImageTokens() const { return m_highlightImageTokens; }
	void setHighlightImageTokens(bool enabled);
	QVariantList commandSpans() const { return m_rawCommandSpans; }
	void setCommandSpans(const QVariantList& spans);

signals:
	void documentChanged();
	void colorChanged();
	void streamingChanged();
	void highlightImageTokensChanged();
	void commandSpansChanged();

private:
	QPointer<QQuickTextDocument> m_document;
	QColor m_color;
	QPointer<LinkHighlighter> m_highlighter; // a child of the text document
	bool m_streaming = false;
	bool m_highlightImageTokens = false;
	QVariantList m_rawCommandSpans;
	QList<QPair<int, int>> m_commandSpans;
};
