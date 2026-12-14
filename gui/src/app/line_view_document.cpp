#include "line_view_document.h"

#include "code_highlighter.h"

#include <QColor>
#include <QFont>
#include <QList>
#include <QStringList>
#include <QTextBlockFormat>
#include <QTextCharFormat>
#include <QTextCursor>
#include <QtAssert>
#include <QtNumeric>

using namespace Qt::StringLiterals;

namespace
{

const QString TextKey = u"text"_s;
const QString KindKey = u"kind"_s;
const QString ColorKey = u"color"_s;
const QString BoldKey = u"bold"_s;
const QString LineKind = u"line"_s;
const QString MatchKind = u"match"_s;
const QString ContextKind = u"context"_s;
const QString GapKind = u"gap"_s;
const QString AddedKind = u"added"_s;
const QString RemovedKind = u"removed"_s;
const QString HunkKind = u"hunk"_s;
const QString FileKind = u"file"_s;
constexpr QChar QtBlockSeparatorStart(u'\uFDD0');
constexpr QChar QtBlockSeparatorEnd(u'\uFDD1');

refgui::app::DiffSide diffSideFor(const QString& kind)
{
	if(kind == RemovedKind)
	{
		return refgui::app::DiffSide::Old;
	}
	if(kind == AddedKind)
	{
		return refgui::app::DiffSide::New;
	}
	if(kind == HunkKind || kind == FileKind)
	{
		return refgui::app::DiffSide::Header;
	}
	return refgui::app::DiffSide::Both;
}

bool shouldApplySpans(LineViewDocument::Mode mode, const QString& kind)
{
	switch(mode)
	{
	case LineViewDocument::Mode::Plain:
		return false;
	case LineViewDocument::Mode::Source:
		return kind == LineKind || kind == MatchKind;
	case LineViewDocument::Mode::Diff:
		return kind == ContextKind || kind == AddedKind || kind == RemovedKind;
	}
	return false;
}

QString singleLineText(QString text)
{
	text.remove(u'\r');
	for(QChar& ch : text)
	{
		if(ch == u'\n'
		   || ch == QChar::LineSeparator
		   || ch == QChar::ParagraphSeparator
		   || ch == QtBlockSeparatorStart
		   || ch == QtBlockSeparatorEnd)
		{
			ch = QChar::ReplacementCharacter;
		}
	}
	return text;
}

} // namespace

LineViewDocument::LineViewDocument(QObject* parent)
	: QObject(parent)
{
}

void LineViewDocument::componentComplete()
{
	m_completed = true;
	rebuild();
}

void LineViewDocument::setDocument(QQuickTextDocument* document)
{
	if(m_document == document)
	{
		return;
	}
	m_document = document;
	m_textDocument = document ? document->textDocument() : nullptr;
	if(m_textDocument)
	{
		m_textDocument->setUndoRedoEnabled(false);
	}
	rebuild();
	emit documentChanged();
}

void LineViewDocument::setRows(const QVariantList& rows)
{
	if(m_rows == rows)
	{
		return;
	}
	m_rows = rows;
	rebuild();
	emit rowsChanged();
}

void LineViewDocument::setFilePath(const QString& filePath)
{
	if(m_filePath == filePath)
	{
		return;
	}
	m_filePath = filePath;
	rebuild();
	emit filePathChanged();
}

void LineViewDocument::setMode(Mode mode)
{
	if(m_mode == mode)
	{
		return;
	}
	m_mode = mode;
	rebuild();
	emit modeChanged();
}

void LineViewDocument::setDark(bool dark)
{
	if(m_dark == dark)
	{
		return;
	}
	m_dark = dark;
	rebuild();
	emit darkChanged();
}

void LineViewDocument::setStyles(const QVariantMap& styles)
{
	if(m_styles == styles)
	{
		return;
	}
	m_styles = styles;
	rebuild();
	emit stylesChanged();
}

void LineViewDocument::setRowHeight(int rowHeight)
{
	if(m_rowHeight == rowHeight)
	{
		return;
	}
	m_rowHeight = rowHeight;
	rebuild();
	emit rowHeightChanged();
}

void LineViewDocument::setSignIndent(qreal signIndent)
{
	if(qFuzzyIsNull(m_signIndent - signIndent))
	{
		return;
	}
	m_signIndent = signIndent;
	rebuild();
	emit signIndentChanged();
}

void LineViewDocument::rebuild()
{
	if(!m_completed || !m_textDocument)
	{
		return;
	}

	if(m_rows.isEmpty())
	{
		QTextCursor cursor(m_textDocument);
		cursor.beginEditBlock();
		cursor.select(QTextCursor::Document);
		cursor.removeSelectedText();
		cursor.setBlockFormat(QTextBlockFormat{});
		cursor.setBlockCharFormat(QTextCharFormat{});
		cursor.endEditBlock();
		return;
	}

	const qsizetype count = m_rows.size();
	QStringList displayTexts;
	QStringList highlightLines;
	QStringList kinds;
	displayTexts.reserve(count);
	highlightLines.reserve(count);
	kinds.reserve(count);

	QList<bool> resetBefore;
	QList<refgui::app::DiffSide> sides;
	if(m_mode == Mode::Source)
	{
		resetBefore.reserve(count);
	}
	else if(m_mode == Mode::Diff)
	{
		sides.reserve(count);
	}

	for(const QVariant& entry : m_rows)
	{
		const QVariantMap row = entry.toMap();
		const QString text = singleLineText(row.value(TextKey).toString());
		const QString kind = row.value(KindKey).toString();
		displayTexts.append(text);
		kinds.append(kind);

		if(m_mode == Mode::Source)
		{
			const bool isGap = (kind == GapKind);
			resetBefore.append(isGap);
			// Pass an empty line for gaps so ellipsis glyphs never enter the highlighter state machine.
			highlightLines.append(isGap ? QString{} : text);
		}
		else if(m_mode == Mode::Diff)
		{
			sides.append(diffSideFor(kind));
			highlightLines.append(text);
		}
	}

	QList<refgui::app::HighlightedLine> highlighted;
	if(m_mode == Mode::Source)
	{
		highlighted = refgui::app::highlightSourceLines(m_filePath, highlightLines, resetBefore, m_dark);
	}
	else if(m_mode == Mode::Diff)
	{
		highlighted = refgui::app::highlightDiffLines(m_filePath, highlightLines, sides, m_dark);
	}

	if(!highlighted.isEmpty())
	{
		Q_ASSERT(highlighted.size() == displayTexts.size());
	}

	QTextCursor cursor(m_textDocument);
	cursor.beginEditBlock();
	cursor.select(QTextCursor::Document);
	cursor.removeSelectedText();

	for(qsizetype i = 0; i < count; ++i)
	{
		const QString& kind = kinds[i];
		const bool isHeader = (kind == FileKind || kind == HunkKind);

		QTextBlockFormat blockFmt;
		blockFmt.setLineHeight(static_cast<qreal>(m_rowHeight), QTextBlockFormat::FixedHeight);
		blockFmt.setTopMargin(0.0);
		blockFmt.setBottomMargin(0.0);
		blockFmt.setLeftMargin(isHeader ? 0.0 : m_signIndent);

		const QVariantMap style = m_styles.value(kind).toMap();
		QTextCharFormat baseCharFmt;
		const QColor baseColor = style.value(ColorKey).value<QColor>();
		if(baseColor.isValid())
		{
			baseCharFmt.setForeground(baseColor);
		}
		if(style.value(BoldKey).toBool())
		{
			baseCharFmt.setFontWeight(QFont::Bold);
		}

		if(i == 0)
		{
			cursor.setBlockFormat(blockFmt);
			cursor.setBlockCharFormat(baseCharFmt);
		}
		else
		{
			cursor.insertBlock(blockFmt, baseCharFmt);
		}

		const QString& text = displayTexts[i];
		const int blockStart = cursor.position();
		cursor.insertText(text, baseCharFmt);

		if(!highlighted.isEmpty() && shouldApplySpans(m_mode, kind))
		{
			for(const refgui::app::HighlightSpan& span : highlighted[i])
			{
				QTextCharFormat fmt = baseCharFmt;
				// Only override foreground when the theme defines one; Breeze leaves Keyword at Normal.
				if(span.foreground.isValid())
				{
					fmt.setForeground(span.foreground);
				}
				fmt.setFontWeight(span.bold ? QFont::Bold : QFont::Normal);
				fmt.setFontItalic(span.italic);
				fmt.setFontUnderline(span.underline);
				fmt.setFontStrikeOut(span.strikeThrough);

				cursor.setPosition(blockStart + span.start);
				cursor.setPosition(blockStart + span.start + span.length, QTextCursor::KeepAnchor);
				cursor.setCharFormat(fmt);
			}
			cursor.setPosition(blockStart + static_cast<int>(text.size()));
		}
	}

	cursor.endEditBlock();
}
