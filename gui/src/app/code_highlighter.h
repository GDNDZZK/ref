#pragma once

#include <QColor>
#include <QList>
#include <QString>
#include <QStringList>

namespace refgui::app
{

struct HighlightSpan
{
	int start = 0;
	int length = 0;
	QColor foreground;
	bool bold = false;
	bool italic = false;
	bool underline = false;
	bool strikeThrough = false;
};

using HighlightedLine = QList<HighlightSpan>;

enum class DiffSide
{
	Both,
	Old,
	New,
	Header,
};

inline constexpr qsizetype MaxHighlightChars = 200'000;

QList<HighlightedLine> highlightSourceLines(
	const QString& filePath,
	const QStringList& lines,
	const QList<bool>& resetBefore,
	bool dark);

QList<HighlightedLine> highlightDiffLines(
	const QString& filePath,
	const QStringList& lines,
	const QList<DiffSide>& sides,
	bool dark);

} // namespace refgui::app
