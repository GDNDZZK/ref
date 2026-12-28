#pragma once

#include <QChar>
#include <QList>
#include <QString>
#include <QStringView>

namespace refgui::session
{

inline constexpr QChar CjkEmphasisSentinel{0x2CF9};

inline constexpr QChar MathPlaceholderOpen{0xE000};
inline constexpr QChar MathPlaceholderClose{0xE001};
inline constexpr char16_t MathPlaceholderDigitBase = 0xE010; // 4-bit nibbles, LSB first (nibble + DigitBase)

struct InlineMathToken
{
	QString tex;
	QString fallback; // latexToUnicode(tex), without Markdown escaping
	QString literal; // parsed as a Markdown attribute, not TeX
};

struct PreparedMarkdown
{
	QString text;
	QList<InlineMathToken> inlineMath;
};

// Operates outside fenced code, indented code, and code spans:
// 1) replaces inline math with PUA placeholders when `mathPlaceholders` is true;
// 2) injects CJK emphasis sentinels when `cjkEmphasis` is true.
PreparedMarkdown prepareMarkdown(QStringView markdown, bool cjkEmphasis, bool mathPlaceholders);

} // namespace refgui::session
