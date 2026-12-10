#pragma once

#include <QList>
#include <QString>
#include <QStringList>
#include <QStringView>

#include <optional>
#include <variant>

namespace refgui::session
{

// Splits prose outside fenced code blocks into Markdown prose and display LaTeX math blocks
// delimited by `$$...$$` or `\[...\]` (single-line or multi-line).
class MathSplitter
{
public:
	struct MathOpened
	{
	};
	struct MathClosed
	{
	};
	struct TextAppended
	{
		QString text;
	};
	using Event = std::variant<MathOpened, MathClosed, TextAppended>;

	QList<Event> feed(QStringView delta);
	QList<Event> finish();

private:
	enum class Delimiter
	{
		Dollar,
		Bracket,
	};

	void appendToLine(QStringView text, QList<Event>& events);
	void endLine(QList<Event>& events, bool endOfInput);
	void emitMathLine(QStringView line, QList<Event>& events);
	void closeMath(QList<Event>& events);
	void abandonBufferedMath(QList<Event>& events);
	static void appendProseText(QStringView text, QList<Event>& events);
	static bool mayBecomeMathOpener(QStringView partialLine);

	std::optional<Delimiter> m_openDelimiter;
	QString m_heldLine;
	bool m_lineReleased = false;
	bool m_mathHasContent = false;
	qsizetype m_mathPendingBreaks = 0;
	bool m_buffered = false;
	QString m_bufferedProse;
	QStringList m_bufferedMathLines;
};

} // namespace refgui::session
