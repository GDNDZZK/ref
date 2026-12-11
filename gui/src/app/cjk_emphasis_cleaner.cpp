#include "cjk_emphasis_cleaner.h"

#include "session/markdown_text.h"

#include <QScopedValueRollback>
#include <QTextDocument>

CjkEmphasisCleaner::CjkEmphasisCleaner(QObject* parent)
	: QObject(parent)
{
}

CjkEmphasisCleaner::~CjkEmphasisCleaner()
{
	if(m_textDocument)
	{
		disconnect(m_textDocument, &QTextDocument::contentsChanged, this, &CjkEmphasisCleaner::cleanIfNeeded);
	}
}

void CjkEmphasisCleaner::setDocument(QQuickTextDocument* document)
{
	if(m_document == document)
	{
		return;
	}
	if(m_textDocument)
	{
		disconnect(m_textDocument, &QTextDocument::contentsChanged, this, &CjkEmphasisCleaner::cleanIfNeeded);
	}
	m_document = document;
	m_textDocument = document ? document->textDocument() : nullptr;
	if(m_textDocument)
	{
		connect(m_textDocument, &QTextDocument::contentsChanged, this, &CjkEmphasisCleaner::cleanIfNeeded);
	}
	cleanIfNeeded();
	emit documentChanged();
}

void CjkEmphasisCleaner::setEnabled(bool enabled)
{
	if(m_enabled == enabled)
	{
		return;
	}
	m_enabled = enabled;
	cleanIfNeeded();
	emit enabledChanged();
}

void CjkEmphasisCleaner::setSourceMarkdown(const QString& markdown)
{
	if(m_sourceMarkdown == markdown)
	{
		return;
	}
	m_sourceMarkdown = markdown;
	cleanIfNeeded();
	emit sourceMarkdownChanged();
}

void CjkEmphasisCleaner::cleanIfNeeded()
{
	if(!m_enabled || m_cleaning || !m_textDocument)
	{
		return;
	}
	const QScopedValueRollback guard(m_cleaning, true);
	refgui::session::stripCjkEmphasisSentinel(m_textDocument, m_sourceMarkdown);
}
