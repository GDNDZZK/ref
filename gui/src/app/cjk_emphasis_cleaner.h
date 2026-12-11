#pragma once

#include <QObject>
#include <QPointer>
#include <QQuickTextDocument>
#include <QString>
#include <QtQmlIntegration>

class QTextDocument;

// Strips CjkEmphasisSentinel (U+2CF9) from a ProseText QTextDocument synchronously after
// QTextDocument::setMarkdown() finishes parsing, giving CommonMark CJK-friendly emphasis
// with zero hidden characters in the document or clipboard.
class CjkEmphasisCleaner : public QObject
{
	Q_OBJECT
	QML_ELEMENT
	Q_PROPERTY(QQuickTextDocument* document READ document WRITE setDocument NOTIFY documentChanged FINAL)
	Q_PROPERTY(bool enabled READ isEnabled WRITE setEnabled NOTIFY enabledChanged FINAL)
	Q_PROPERTY(QString sourceMarkdown READ sourceMarkdown WRITE setSourceMarkdown NOTIFY sourceMarkdownChanged FINAL)

public:
	explicit CjkEmphasisCleaner(QObject* parent = nullptr);
	~CjkEmphasisCleaner() override;

	QQuickTextDocument* document() const { return m_document; }
	void setDocument(QQuickTextDocument* document);

	bool isEnabled() const { return m_enabled; }
	void setEnabled(bool enabled);

	QString sourceMarkdown() const { return m_sourceMarkdown; }
	void setSourceMarkdown(const QString& markdown);

signals:
	void documentChanged();
	void enabledChanged();
	void sourceMarkdownChanged();

private:
	void cleanIfNeeded();

	QPointer<QQuickTextDocument> m_document;
	QPointer<QTextDocument> m_textDocument;
	bool m_enabled = false;
	QString m_sourceMarkdown;
	bool m_cleaning = false;
};
