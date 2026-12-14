#include "session/markdown_text.h"

#include <QCoreApplication>
#include <QGuiApplication>
#include <QHash>
#include <QList>
#include <QStringView>
#include <QTextBlock>
#include <QTextCursor>
#include <QTextDocument>
#include <QTextFragment>

#include <algorithm>
#include <iterator>
#include <optional>

using namespace Qt::StringLiterals;

namespace refgui::session
{

namespace
{

// The length of the run of `character` that starts at `from`.
qsizetype runLength(QStringView text, qsizetype from, QChar character)
{
	qsizetype end = from;
	while(end < text.size() && text.at(end) == character)
	{
		++end;
	}
	return end - from;
}

// Where the code span opened by the `fenceLength` backticks at `from` ends (after its closing
// run), or -1 when no run of the same length follows on its line (`sameLineOnly`) or at all. A
// span can run over a line break, but not over a paragraph or other block boundary, and telling
// those apart is the renderer's business: a closing run past the line could be in another
// paragraph, and what looks like code there would let an image through.
qsizetype codeSpanEnd(QStringView text, qsizetype from, qsizetype fenceLength, bool sameLineOnly)
{
	qsizetype position = from + fenceLength;
	while(position < text.size() && !(sameLineOnly && text.at(position) == u'\n'))
	{
		if(text.at(position) != u'`')
		{
			++position;
			continue;
		}
		const qsizetype run = runLength(text, position, u'`');
		if(run == fenceLength)
		{
			return position + run;
		}
		position += run;
	}
	return -1;
}

bool opensTagOrComment(QChar next)
{
	return next.isLetter() || next == u'/' || next == u'!' || next == u'?';
}

bool isUnescapedAt(QStringView text, qsizetype pos)
{
	qsizetype backslashes = 0;
	while(pos > backslashes && text.at(pos - 1 - backslashes) == u'\\')
	{
		++backslashes;
	}
	return (backslashes % 2) == 0;
}

const QHash<QString, QString>& latexSymbols()
{
	static const QHash<QString, QString> table = {
		// Lowercase Greek
		{u"alpha"_s, u"α"_s},       {u"beta"_s, u"β"_s},        {u"gamma"_s, u"γ"_s},
		{u"delta"_s, u"δ"_s},       {u"epsilon"_s, u"ϵ"_s},     {u"varepsilon"_s, u"ε"_s},
		{u"zeta"_s, u"ζ"_s},        {u"eta"_s, u"η"_s},         {u"theta"_s, u"θ"_s},
		{u"vartheta"_s, u"ϑ"_s},    {u"iota"_s, u"ι"_s},        {u"kappa"_s, u"κ"_s},
		{u"lambda"_s, u"λ"_s},      {u"mu"_s, u"μ"_s},          {u"nu"_s, u"ν"_s},
		{u"xi"_s, u"ξ"_s},          {u"pi"_s, u"π"_s},          {u"varpi"_s, u"ϖ"_s},
		{u"rho"_s, u"ρ"_s},         {u"varrho"_s, u"ϱ"_s},      {u"sigma"_s, u"σ"_s},
		{u"varsigma"_s, u"ς"_s},    {u"tau"_s, u"τ"_s},         {u"upsilon"_s, u"υ"_s},
		{u"phi"_s, u"ϕ"_s},         {u"varphi"_s, u"φ"_s},      {u"chi"_s, u"χ"_s},
		{u"psi"_s, u"ψ"_s},         {u"omega"_s, u"ω"_s},
		// Uppercase Greek
		{u"Gamma"_s, u"Γ"_s},       {u"Delta"_s, u"Δ"_s},       {u"Theta"_s, u"Θ"_s},
		{u"Lambda"_s, u"Λ"_s},      {u"Xi"_s, u"Ξ"_s},          {u"Pi"_s, u"Π"_s},
		{u"Sigma"_s, u"Σ"_s},       {u"Upsilon"_s, u"Υ"_s},     {u"Phi"_s, u"Φ"_s},
		{u"Psi"_s, u"Ψ"_s},         {u"Omega"_s, u"Ω"_s},
		// Binary operators & punctuation
		{u"times"_s, u"×"_s},       {u"div"_s, u"÷"_s},         {u"cdot"_s, u"·"_s},
		{u"cdots"_s, u"⋯"_s},       {u"ldots"_s, u"…"_s},       {u"dots"_s, u"…"_s},
		{u"vdots"_s, u"⋮"_s},       {u"ddots"_s, u"⋱"_s},       {u"pm"_s, u"±"_s},
		{u"mp"_s, u"∓"_s},          {u"ast"_s, u"∗"_s},         {u"star"_s, u"⋆"_s},
		{u"circ"_s, u"∘"_s},        {u"bullet"_s, u"•"_s},      {u"oplus"_s, u"⊕"_s},
		{u"ominus"_s, u"⊖"_s},      {u"otimes"_s, u"⊗"_s},      {u"oslash"_s, u"⊘"_s},
		{u"odot"_s, u"⊙"_s},        {u"dagger"_s, u"†"_s},      {u"ddagger"_s, u"‡"_s},
		{u"setminus"_s, u"∖"_s},    {u"wedge"_s, u"∧"_s},       {u"vee"_s, u"∨"_s},
		{u"cap"_s, u"∩"_s},         {u"cup"_s, u"∪"_s},         {u"uplus"_s, u"⊎"_s},
		{u"sqcap"_s, u"⊓"_s},       {u"sqcup"_s, u"⊔"_s},
		// Relations
		{u"leq"_s, u"≤"_s},         {u"le"_s, u"≤"_s},          {u"geq"_s, u"≥"_s},
		{u"ge"_s, u"≥"_s},          {u"neq"_s, u"≠"_s},         {u"ne"_s, u"≠"_s},
		{u"approx"_s, u"≈"_s},      {u"equiv"_s, u"≡"_s},       {u"sim"_s, u"∼"_s},
		{u"simeq"_s, u"≃"_s},       {u"cong"_s, u"≅"_s},        {u"propto"_s, u"∝"_s},
		{u"ll"_s, u"≪"_s},          {u"gg"_s, u"≫"_s},          {u"prec"_s, u"≺"_s},
		{u"succ"_s, u"≻"_s},        {u"preceq"_s, u"⪯"_s},      {u"succeq"_s, u"⪰"_s},
		{u"subset"_s, u"⊂"_s},      {u"supset"_s, u"⊃"_s},      {u"subseteq"_s, u"⊆"_s},
		{u"supseteq"_s, u"⊇"_s},    {u"nsubseteq"_s, u"⊈"_s},   {u"nsupseteq"_s, u"⊉"_s},
		{u"in"_s, u"∈"_s},          {u"notin"_s, u"∉"_s},       {u"ni"_s, u"∋"_s},
		{u"mid"_s, u"∣"_s},         {u"nmid"_s, u"∤"_s},        {u"parallel"_s, u"∥"_s},
		{u"perp"_s, u"⊥"_s},        {u"vdash"_s, u"⊢"_s},       {u"models"_s, u"⊨"_s},
		{u"triangleq"_s, u"≜"_s},   {u"doteq"_s, u"≐"_s},       {u"asymp"_s, u"≍"_s},
		// Arrows
		{u"to"_s, u"→"_s},          {u"rightarrow"_s, u"→"_s},  {u"leftarrow"_s, u"←"_s},
		{u"gets"_s, u"←"_s},        {u"leftrightarrow"_s, u"↔"_s}, {u"Rightarrow"_s, u"⇒"_s},
		{u"implies"_s, u"⇒"_s},     {u"Leftarrow"_s, u"⇐"_s},   {u"Leftrightarrow"_s, u"⇔"_s},
		{u"iff"_s, u"⇔"_s},         {u"mapsto"_s, u"↦"_s},      {u"uparrow"_s, u"↑"_s},
		{u"downarrow"_s, u"↓"_s},   {u"updownarrow"_s, u"↕"_s}, {u"Uparrow"_s, u"⇑"_s},
		{u"Downarrow"_s, u"⇓"_s},   {u"nearrow"_s, u"↗"_s},     {u"searrow"_s, u"↘"_s},
		{u"swarrow"_s, u"↙"_s},     {u"nwarrow"_s, u"↖"_s},     {u"hookrightarrow"_s, u"↪"_s},
		{u"hookleftarrow"_s, u"↩"_s},
		// Logic, sets, calculus, geometry, misc
		{u"forall"_s, u"∀"_s},      {u"exists"_s, u"∃"_s},      {u"nexists"_s, u"∄"_s},
		{u"neg"_s, u"¬"_s},         {u"lnot"_s, u"¬"_s},        {u"land"_s, u"∧"_s},
		{u"lor"_s, u"∨"_s},         {u"top"_s, u"⊤"_s},         {u"bot"_s, u"⊥"_s},
		{u"emptyset"_s, u"∅"_s},    {u"varnothing"_s, u"∅"_s},  {u"infty"_s, u"∞"_s},
		{u"partial"_s, u"∂"_s},     {u"nabla"_s, u"∇"_s},       {u"sum"_s, u"∑"_s},
		{u"prod"_s, u"∏"_s},        {u"coprod"_s, u"∐"_s},      {u"int"_s, u"∫"_s},
		{u"iint"_s, u"∬"_s},        {u"iiint"_s, u"∭"_s},       {u"oint"_s, u"∮"_s},
		{u"bigcup"_s, u"⋃"_s},      {u"bigcap"_s, u"⋂"_s},      {u"bigvee"_s, u"⋁"_s},
		{u"bigwedge"_s, u"⋀"_s},    {u"bigoplus"_s, u"⊕"_s},    {u"bigotimes"_s, u"⊗"_s},
		{u"hbar"_s, u"ℏ"_s},        {u"ell"_s, u"ℓ"_s},         {u"wp"_s, u"℘"_s},
		{u"Re"_s, u"ℜ"_s},          {u"Im"_s, u"ℑ"_s},          {u"aleph"_s, u"ℵ"_s},
		{u"angle"_s, u"∠"_s},       {u"measuredangle"_s, u"∡"_s}, {u"triangle"_s, u"△"_s},
		{u"square"_s, u"□"_s},      {u"blacksquare"_s, u"■"_s}, {u"diamond"_s, u"◇"_s},
		{u"checkmark"_s, u"✓"_s},   {u"prime"_s, u"′"_s},       {u"degree"_s, u"°"_s},
		{u"therefore"_s, u"∴"_s},   {u"because"_s, u"∵"_s},     {u"lfloor"_s, u"⌊"_s},
		{u"rfloor"_s, u"⌋"_s},      {u"lceil"_s, u"⌈"_s},       {u"rceil"_s, u"⌉"_s},
		{u"langle"_s, u"⟨"_s},      {u"rangle"_s, u"⟩"_s},
		// Spacing
		{u"quad"_s, u" "_s},        {u"qquad"_s, u"  "_s},
		// Standard math functions
		{u"sin"_s, u"sin"_s},       {u"cos"_s, u"cos"_s},       {u"tan"_s, u"tan"_s},
		{u"cot"_s, u"cot"_s},       {u"sec"_s, u"sec"_s},       {u"csc"_s, u"csc"_s},
		{u"arcsin"_s, u"arcsin"_s}, {u"arccos"_s, u"arccos"_s}, {u"arctan"_s, u"arctan"_s},
		{u"sinh"_s, u"sinh"_s},     {u"cosh"_s, u"cosh"_s},     {u"tanh"_s, u"tanh"_s},
		{u"log"_s, u"log"_s},       {u"ln"_s, u"ln"_s},         {u"lg"_s, u"lg"_s},
		{u"exp"_s, u"exp"_s},       {u"lim"_s, u"lim"_s},       {u"limsup"_s, u"lim sup"_s},
		{u"liminf"_s, u"lim inf"_s}, {u"sup"_s, u"sup"_s},      {u"inf"_s, u"inf"_s},
		{u"max"_s, u"max"_s},       {u"min"_s, u"min"_s},       {u"arg"_s, u"arg"_s},
		{u"det"_s, u"det"_s},       {u"dim"_s, u"dim"_s},       {u"gcd"_s, u"gcd"_s},
		{u"hom"_s, u"hom"_s},       {u"ker"_s, u"ker"_s},       {u"deg"_s, u"deg"_s},
		{u"Pr"_s, u"Pr"_s},         {u"mod"_s, u"mod"_s},       {u"bmod"_s, u"mod"_s},
		{u"pmod"_s, u"mod"_s},
	};
	return table;
}

QChar superscriptChar(QChar ch)
{
	switch(ch.unicode())
	{
	case u'0': return QChar(0x2070);
	case u'1': return QChar(0x00B9);
	case u'2': return QChar(0x00B2);
	case u'3': return QChar(0x00B3);
	case u'4': return QChar(0x2074);
	case u'5': return QChar(0x2075);
	case u'6': return QChar(0x2076);
	case u'7': return QChar(0x2077);
	case u'8': return QChar(0x2078);
	case u'9': return QChar(0x2079);
	case u'+': return QChar(0x207A);
	case u'-': return QChar(0x207B);
	case u'=': return QChar(0x207C);
	case u'(': return QChar(0x207D);
	case u')': return QChar(0x207E);
	case u'n': return QChar(0x207F);
	case u'i': return QChar(0x2071);
	default: return {};
	}
}

QChar subscriptChar(QChar ch)
{
	switch(ch.unicode())
	{
	case u'0': return QChar(0x2080);
	case u'1': return QChar(0x2081);
	case u'2': return QChar(0x2082);
	case u'3': return QChar(0x2083);
	case u'4': return QChar(0x2084);
	case u'5': return QChar(0x2085);
	case u'6': return QChar(0x2086);
	case u'7': return QChar(0x2087);
	case u'8': return QChar(0x2088);
	case u'9': return QChar(0x2089);
	case u'+': return QChar(0x208A);
	case u'-': return QChar(0x208B);
	case u'=': return QChar(0x208C);
	case u'(': return QChar(0x208D);
	case u')': return QChar(0x208E);
	case u'a': return QChar(0x2090);
	case u'e': return QChar(0x2091);
	case u'h': return QChar(0x2095);
	case u'i': return QChar(0x1D62);
	case u'j': return QChar(0x2C7C);
	case u'k': return QChar(0x2096);
	case u'l': return QChar(0x2097);
	case u'm': return QChar(0x2098);
	case u'n': return QChar(0x2099);
	case u'o': return QChar(0x2092);
	case u'p': return QChar(0x209A);
	case u'r': return QChar(0x1D63);
	case u's': return QChar(0x209B);
	case u't': return QChar(0x209C);
	case u'u': return QChar(0x1D64);
	case u'v': return QChar(0x1D65);
	case u'x': return QChar(0x2093);
	default: return {};
	}
}

QString toBlackboardBold(QStringView text)
{
	QString out;
	out.reserve(text.size());
	for(const QChar ch : text)
	{
		switch(ch.unicode())
		{
		case u'C': out += u"ℂ"_s; break;
		case u'E': out += u"𝔼"_s; break;
		case u'F': out += u"𝔽"_s; break;
		case u'H': out += u"ℍ"_s; break;
		case u'N': out += u"ℕ"_s; break;
		case u'P': out += u"ℙ"_s; break;
		case u'Q': out += u"ℚ"_s; break;
		case u'R': out += u"ℝ"_s; break;
		case u'Z': out += u"ℤ"_s; break;
		case u'1': out += u"𝟙"_s; break;
		default: out += ch; break;
		}
	}
	return out;
}

bool needsGroupingParens(QStringView text)
{
	const QStringView trimmed = text.trimmed();
	if(trimmed.size() <= 1)
	{
		return false;
	}
	int depth = 0;
	for(const QChar ch : trimmed)
	{
		if(ch == u'(')
		{
			++depth;
		}
		else if(ch == u')' && depth > 0)
		{
			--depth;
		}
		else if(depth == 0 && (ch == u'+' || ch == u'-' || ch == u'*' || ch == u'/' || ch.isSpace()))
		{
			return true;
		}
	}
	return false;
}

QString formatScript(const QString& rawArg, bool superscript)
{
	const QString arg = rawArg.trimmed();
	if(arg.isEmpty())
	{
		return {};
	}
	if(superscript)
	{
		if(arg == u"∘"_s)
		{
			return u"°"_s;
		}
		if(arg == u"′"_s || arg == u"'"_s)
		{
			return u"′"_s;
		}
		if(arg == u"⊤"_s)
		{
			return u"ᵀ"_s;
		}
	}
	QString mapped;
	mapped.reserve(arg.size());
	bool allMapped = true;
	for(const QChar ch : arg)
	{
		const QChar converted = superscript ? superscriptChar(ch) : subscriptChar(ch);
		if(converted.isNull())
		{
			allMapped = false;
			break;
		}
		mapped += converted;
	}
	if(allMapped)
	{
		return mapped;
	}
	const QString prefix = superscript ? u"^"_s : u"_"_s;
	const bool wrap = arg.size() > 1 && !(arg.startsWith(u'(') && arg.endsWith(u')'));
	return wrap ? prefix + u'(' + arg + u')' : prefix + arg;
}

constexpr qsizetype MaxInlineMathLength = 4096;
constexpr int MaxLatexRecursionDepth = 64;

class LatexParser
{
public:
	explicit LatexParser(QStringView src)
		: m_src(src)
	{
	}

	bool depthExceeded() const { return m_depthExceeded; }

	QString parse(QChar stopChar = QChar())
	{
		DepthGuard guard(*this);
		if(!guard.ok())
		{
			return {};
		}
		QString out;
		if(m_depth == 1)
		{
			out.reserve(m_src.size());
		}
		while(m_pos < m_src.size() && !m_depthExceeded)
		{
			const QChar ch = m_src.at(m_pos);
			if(!stopChar.isNull() && ch == stopChar)
			{
				++m_pos;
				break;
			}
			if(ch == u'{')
			{
				++m_pos;
				out += parse(u'}');
				continue;
			}
			if(ch == u'}')
			{
				++m_pos;
				continue;
			}
			if(ch == u'\\')
			{
				out += parseCommand();
				continue;
			}
			if(ch == u'^' || ch == u'_')
			{
				const bool isSup = (ch == u'^');
				++m_pos;
				skipSpaces();
				out += formatScript(readArg(), isSup);
				continue;
			}
			if(ch.isSpace())
			{
				skipSpaces();
				if(!out.isEmpty() && !out.endsWith(u' '))
				{
					out += u' ';
				}
				continue;
			}
			out += ch;
			++m_pos;
		}
		return out;
	}

private:
	struct DepthGuard
	{
		explicit DepthGuard(LatexParser& parser)
			: m_parser(parser)
		{
			if(m_parser.m_depth >= MaxLatexRecursionDepth)
			{
				m_parser.m_depthExceeded = true;
			}
			else
			{
				++m_parser.m_depth;
				m_entered = true;
			}
		}

		~DepthGuard()
		{
			if(m_entered)
			{
				--m_parser.m_depth;
			}
		}

		DepthGuard(const DepthGuard&) = delete;
		DepthGuard& operator=(const DepthGuard&) = delete;

		bool ok() const { return m_entered && !m_parser.m_depthExceeded; }

	private:
		LatexParser& m_parser;
		bool m_entered = false;
	};

	void skipSpaces()
	{
		while(m_pos < m_src.size() && m_src.at(m_pos).isSpace())
		{
			++m_pos;
		}
	}

	QString readRawGroup()
	{
		DepthGuard guard(*this);
		if(!guard.ok())
		{
			return {};
		}
		skipSpaces();
		if(m_pos < m_src.size() && m_src.at(m_pos) == u'{')
		{
			++m_pos;
			const qsizetype start = m_pos;
			int depth = 1;
			while(m_pos < m_src.size() && depth > 0)
			{
				const QChar ch = m_src.at(m_pos);
				if(ch == u'\\' && m_pos + 1 < m_src.size())
				{
					m_pos += 2;
					continue;
				}
				if(ch == u'{')
				{
					++depth;
				}
				else if(ch == u'}')
				{
					--depth;
					if(depth == 0)
					{
						const QString inner = m_src.sliced(start, m_pos - start).toString();
						++m_pos;
						return inner;
					}
				}
				++m_pos;
			}
			return m_src.sliced(start).toString();
		}
		return readArg();
	}

	QString readArg()
	{
		DepthGuard guard(*this);
		if(!guard.ok())
		{
			return {};
		}
		skipSpaces();
		if(m_pos >= m_src.size())
		{
			return {};
		}
		const QChar ch = m_src.at(m_pos);
		if(ch == u'{')
		{
			++m_pos;
			return parse(u'}');
		}
		if(ch == u'\\')
		{
			return parseCommand();
		}
		++m_pos;
		return QString(1, ch);
	}

	QString parseCommand()
	{
		DepthGuard guard(*this);
		if(!guard.ok())
		{
			return {};
		}
		++m_pos; // skip '\'
		if(m_pos >= m_src.size())
		{
			return u"\\"_s;
		}
		const QChar first = m_src.at(m_pos);
		if(!first.isLetter())
		{
			++m_pos;
			switch(first.unicode())
			{
			case u'\\':
			case u',':
			case u':':
			case u';':
			case u' ':
				return u" "_s;
			case u'!':
				return {};
			case u'|':
				return u"‖"_s;
			case u'{':
			case u'}':
			case u'%':
			case u'$':
			case u'&':
			case u'#':
			case u'_':
				return QString(1, first);
			default:
				return u"\\"_s + first;
			}
		}

		const qsizetype nameStart = m_pos;
		while(m_pos < m_src.size() && m_src.at(m_pos).isLetter())
		{
			++m_pos;
		}
		const QString cmd = m_src.sliced(nameStart, m_pos - nameStart).toString();

		if(cmd == "frac"_L1 || cmd == "dfrac"_L1 || cmd == "tfrac"_L1 || cmd == "cfrac"_L1)
		{
			const QString num = readArg().trimmed();
			if(m_depthExceeded)
			{
				return {};
			}
			const QString den = readArg().trimmed();
			const QString numFmt = needsGroupingParens(num) ? u'(' + num + u')' : num;
			const QString denFmt = needsGroupingParens(den) ? u'(' + den + u')' : den;
			return numFmt + u'/' + denFmt;
		}
		if(cmd == "binom"_L1 || cmd == "dbinom"_L1 || cmd == "tbinom"_L1)
		{
			const QString n = readArg().trimmed();
			if(m_depthExceeded)
			{
				return {};
			}
			const QString k = readArg().trimmed();
			return u"C("_s + n + u", "_s + k + u')';
		}
		if(cmd == "sqrt"_L1)
		{
			skipSpaces();
			QString rootPrefix;
			if(m_pos < m_src.size() && m_src.at(m_pos) == u'[')
			{
				++m_pos;
				rootPrefix = formatScript(parse(u']'), true);
				if(m_depthExceeded)
				{
					return {};
				}
			}
			const QString inner = readArg().trimmed();
			const QString body = inner.size() > 1 ? u'(' + inner + u')' : inner;
			return rootPrefix + u'√' + body;
		}
		if(cmd == "mathbb"_L1)
		{
			return toBlackboardBold(readArg());
		}
		if(cmd == "text"_L1 || cmd == "textrm"_L1 || cmd == "textbf"_L1 || cmd == "textit"_L1)
		{
			return readRawGroup();
		}
		if(cmd == "mathrm"_L1 || cmd == "mathbf"_L1 || cmd == "mathit"_L1 || cmd == "mathsf"_L1
		   || cmd == "mathtt"_L1 || cmd == "operatorname"_L1 || cmd == "mathcal"_L1
		   || cmd == "mathfrak"_L1 || cmd == "boldsymbol"_L1 || cmd == "bm"_L1)
		{
			return readArg();
		}
		if(cmd == "left"_L1 || cmd == "right"_L1 || cmd == "big"_L1 || cmd == "Big"_L1
		   || cmd == "bigg"_L1 || cmd == "Bigg"_L1 || cmd == "bigl"_L1 || cmd == "bigr"_L1
		   || cmd == "Bigl"_L1 || cmd == "Bigr"_L1 || cmd == "biggl"_L1 || cmd == "biggr"_L1)
		{
			if(m_pos < m_src.size() && m_src.at(m_pos) == u'.')
			{
				++m_pos;
			}
			return {};
		}
		if(cmd == "hat"_L1 || cmd == "widehat"_L1)
		{
			const QString inner = readArg().trimmed();
			return inner.size() == 1 ? inner + QChar(0x0302) : u"hat("_s + inner + u')';
		}
		if(cmd == "bar"_L1 || cmd == "overline"_L1)
		{
			const QString inner = readArg().trimmed();
			return inner.size() == 1 ? inner + QChar(0x0304) : u"bar("_s + inner + u')';
		}
		if(cmd == "tilde"_L1 || cmd == "widetilde"_L1)
		{
			const QString inner = readArg().trimmed();
			return inner.size() == 1 ? inner + QChar(0x0303) : u"tilde("_s + inner + u')';
		}
		if(cmd == "vec"_L1)
		{
			const QString inner = readArg().trimmed();
			return inner.size() == 1 ? inner + QChar(0x20D7) : u"vec("_s + inner + u')';
		}
		if(cmd == "dot"_L1)
		{
			const QString inner = readArg().trimmed();
			return inner.size() == 1 ? inner + QChar(0x0307) : u"dot("_s + inner + u')';
		}
		if(cmd == "ddot"_L1)
		{
			const QString inner = readArg().trimmed();
			return inner.size() == 1 ? inner + QChar(0x0308) : u"ddot("_s + inner + u')';
		}

		const auto& symbols = latexSymbols();
		if(const auto it = symbols.constFind(cmd); it != symbols.constEnd())
		{
			return it.value();
		}
		return u'\\' + cmd;
	}

	QStringView m_src;
	qsizetype m_pos = 0;
	int m_depth = 0;
	bool m_depthExceeded = false;
};

QString latexToUnicode(QStringView tex)
{
	const QStringView trimmed = tex.trimmed();
	if(trimmed.size() > MaxInlineMathLength)
	{
		return trimmed.toString();
	}
	LatexParser parser(trimmed);
	const QString parsed = parser.parse();
	if(parser.depthExceeded())
	{
		return trimmed.toString();
	}
	return parsed.trimmed();
}

// Escapes Markdown-active syntax and raw HTML tags in converted math text so QTextDocument
// renders the Unicode formula verbatim without fetching images or italicizing subscripts.
QString sanitizeMathForMarkdown(const QString& text)
{
	QString out;
	out.reserve(text.size());
	for(qsizetype i = 0; i < text.size(); ++i)
	{
		const QChar ch = text.at(i);
		const QChar next = i + 1 < text.size() ? text.at(i + 1) : QChar();
		if(ch == u'<' && !next.isNull() && opensTagOrComment(next))
		{
			out += u"\\<"_s;
			continue;
		}
		if(ch == u'!' && next == u'[')
		{
			out += u"!\\["_s;
			++i;
			continue;
		}
		if(ch == u'_' || ch == u'*' || ch == u'`' || ch == u'~')
		{
			out += u'\\';
			out += ch;
			continue;
		}
		out += ch;
	}
	return out;
}

qsizetype findClosingParenMath(QStringView markdown, qsizetype openPos)
{
	qsizetype pos = openPos + 2;
	while(pos + 1 < markdown.size())
	{
		if(markdown.at(pos) == u'\n' && markdown.at(pos + 1) == u'\n')
		{
			return -1;
		}
		if(markdown.at(pos) == u'`')
		{
			return -1;
		}
		if(markdown.at(pos) == u'\\' && markdown.at(pos + 1) == u')' && isUnescapedAt(markdown, pos))
		{
			return pos;
		}
		++pos;
	}
	return -1;
}

qsizetype findClosingDoubleDollar(QStringView markdown, qsizetype openPos)
{
	qsizetype pos = openPos + 2;
	while(pos + 1 < markdown.size())
	{
		if(markdown.at(pos) == u'\n' && markdown.at(pos + 1) == u'\n')
		{
			return -1;
		}
		if(markdown.at(pos) == u'`')
		{
			return -1;
		}
		if(markdown.at(pos) == u'$' && markdown.at(pos + 1) == u'$' && isUnescapedAt(markdown, pos))
		{
			return pos;
		}
		++pos;
	}
	return -1;
}

qsizetype findClosingSingleDollar(QStringView markdown, qsizetype openPos)
{
	if(openPos > 0)
	{
		const QChar prev = markdown.at(openPos - 1);
		if(prev == u'$' || (prev.isDigit() && prev <= u'9'))
		{
			return -1;
		}
	}
	if(openPos + 1 >= markdown.size() || markdown.at(openPos + 1).isSpace())
	{
		return -1;
	}

	qsizetype pos = openPos + 1;
	while(pos < markdown.size())
	{
		const QChar ch = markdown.at(pos);
		if(ch == u'\n' || ch == u'`')
		{
			return -1;
		}
		if(ch == u'\\')
		{
			if(pos + 1 < markdown.size())
			{
				pos += 2;
				continue;
			}
			return -1;
		}
		if(ch == u'$')
		{
			if(pos + 1 < markdown.size() && markdown.at(pos + 1) == u'$')
			{
				return -1;
			}
			if(markdown.at(pos - 1).isSpace())
			{
				return -1;
			}
			if(pos + 1 < markdown.size())
			{
				const QChar after = markdown.at(pos + 1);
				if(after.isDigit() && after <= u'9')
				{
					return -1;
				}
			}
			return pos;
		}
		++pos;
	}
	return -1;
}

// Copies the run of backticks at `from` to `out`: with its code span when the span closes on
// this line, else escaped where a later run could pair with it. Returns where the text goes on.
qsizetype escapeBackticks(QStringView markdown, qsizetype from, QString& out)
{
	const qsizetype fenceLength = runLength(markdown, from, u'`');
	const qsizetype end = codeSpanEnd(markdown, from, fenceLength, true);
	if(end >= 0)
	{
		out += markdown.sliced(from, end - from);
		return end;
	}
	// No span on this line. The renderer might still pair these with a run further down,
	// so they are escaped unless nothing is there to pair with.
	const bool canPair = codeSpanEnd(markdown, from, fenceLength, false) >= 0;
	for(qsizetype tick = 0; tick < fenceLength; ++tick)
	{
		out += canPair ? u"\\`"_s : u"`"_s;
	}
	return from + fenceLength;
}

QString makeInlineMathMarker(qsizetype index)
{
	QString marker;
	marker += MathPlaceholderOpen;
	quint64 value = static_cast<quint64>(index);
	do
	{
		marker += QChar(static_cast<char16_t>(MathPlaceholderDigitBase + static_cast<char16_t>(value & 0xF)));
		value >>= 4;
	} while(value > 0);
	marker += MathPlaceholderClose;
	return marker;
}

void appendInlineMath(QStringView inner, QList<InlineMathSpan>* spansOut, QString& out)
{
	const QString fallbackMd = sanitizeMathForMarkdown(latexToUnicode(inner));
	if(spansOut != nullptr)
	{
		const QString marker = makeInlineMathMarker(spansOut->size());
		spansOut->append(InlineMathSpan{inner.toString(), fallbackMd, marker});
		out += marker;
		return;
	}
	out += fallbackMd;
}

// Escapes tags, turns images into links, and converts inline LaTeX math into Unicode in running
// text (or sentinel markers when `spansOut` is non-null); code spans stay as they are.
QString displayInline(QStringView markdown, QList<InlineMathSpan>* spansOut = nullptr)
{
	QString out;
	out.reserve(markdown.size());
	qsizetype i = 0;
	while(i < markdown.size())
	{
		const QChar current = markdown.at(i);
		const QChar next = i + 1 < markdown.size() ? markdown.at(i + 1) : QChar();

		if(current == u'\\' && next == u'(')
		{
			const qsizetype close = findClosingParenMath(markdown, i);
			if(close >= 0)
			{
				const QStringView inner = markdown.sliced(i + 2, close - (i + 2));
				if(!inner.trimmed().isEmpty())
				{
					appendInlineMath(inner, spansOut, out);
					i = close + 2;
					continue;
				}
			}
		}
		if(current == u'\\' && !next.isNull())
		{
			out += markdown.sliced(i, 2);
			i += 2;
			continue;
		}
		if(current == u'`')
		{
			i = escapeBackticks(markdown, i, out);
			continue;
		}
		if(current == u'$')
		{
			if(next == u'$')
			{
				const qsizetype close = findClosingDoubleDollar(markdown, i);
				if(close >= 0)
				{
					const QStringView inner = markdown.sliced(i + 2, close - (i + 2));
					if(!inner.trimmed().isEmpty())
					{
						appendInlineMath(inner, spansOut, out);
						i = close + 2;
						continue;
					}
				}
				out += u"$$"_s;
				i += 2;
				continue;
			}
			const qsizetype close = findClosingSingleDollar(markdown, i);
			if(close >= 0)
			{
				const QStringView inner = markdown.sliced(i + 1, close - (i + 1));
				if(!inner.trimmed().isEmpty())
				{
					appendInlineMath(inner, spansOut, out);
					i = close + 1;
					continue;
				}
			}
		}
		if(current == u'!' && next == u'[')
		{
			// The image becomes a link. After another "!", dropping this one would make "![" again.
			const bool afterBang = out.endsWith(u'!');
			out += afterBang ? u"\\["_s : u"["_s;
			i += 2;
			continue;
		}
		if(current == u'<' && opensTagOrComment(next))
		{
			out += u"\\<"_s;
			++i;
			continue;
		}
		out += current;
		++i;
	}
	return out;
}

QString prepareInlineSegment(QStringView markdown, bool mathPlaceholders, QList<InlineMathToken>& inlineMath)
{
	QString out;
	out.reserve(markdown.size());
	qsizetype i = 0;
	while(i < markdown.size())
	{
		const QChar current = markdown.at(i);
		const QChar next = i + 1 < markdown.size() ? markdown.at(i + 1) : QChar();

		if(mathPlaceholders && current == u'\\' && next == u'(')
		{
			const qsizetype close = findClosingParenMath(markdown, i);
			if(close >= 0)
			{
				const QStringView inner = markdown.sliced(i + 2, close - (i + 2));
				if(!inner.trimmed().isEmpty())
				{
					const QString marker = makeInlineMathMarker(inlineMath.size());
					inlineMath.append(InlineMathToken{inner.toString(), latexToUnicode(inner)});
					out += marker;
					i = close + 2;
					continue;
				}
			}
		}
		if(current == u'\\' && !next.isNull())
		{
			out += markdown.sliced(i, 2);
			i += 2;
			continue;
		}
		if(current == u'`')
		{
			i = escapeBackticks(markdown, i, out);
			continue;
		}
		if(mathPlaceholders && current == u'$')
		{
			if(next == u'$')
			{
				const qsizetype close = findClosingDoubleDollar(markdown, i);
				if(close >= 0)
				{
					const QStringView inner = markdown.sliced(i + 2, close - (i + 2));
					if(!inner.trimmed().isEmpty())
					{
						const QString marker = makeInlineMathMarker(inlineMath.size());
						inlineMath.append(InlineMathToken{inner.toString(), latexToUnicode(inner)});
						out += marker;
						i = close + 2;
						continue;
					}
				}
				out += u"$$"_s;
				i += 2;
				continue;
			}
			const qsizetype close = findClosingSingleDollar(markdown, i);
			if(close >= 0)
			{
				const QStringView inner = markdown.sliced(i + 1, close - (i + 1));
				if(!inner.trimmed().isEmpty())
				{
					const QString marker = makeInlineMathMarker(inlineMath.size());
					inlineMath.append(InlineMathToken{inner.toString(), latexToUnicode(inner)});
					out += marker;
					i = close + 1;
					continue;
				}
			}
		}
		out += current;
		++i;
	}
	return out;
}

constexpr qsizetype TabWidth = 4;
constexpr qsizetype IndentedCodeIndent = 4; // columns past the enclosing list item
constexpr qsizetype MaxFenceIndent = 3;
constexpr qsizetype MinFenceLength = 3;

// A code fence that is open: ``` or ~~~, at least `length` long.
struct Fence
{
	QChar marker;
	qsizetype length;
};

// Columns of leading white space.
qsizetype indentOf(QStringView line)
{
	qsizetype columns = 0;
	for(const QChar character : line)
	{
		if(character == u' ')
		{
			++columns;
		}
		else if(character == u'\t')
		{
			columns += TabWidth - columns % TabWidth;
		}
		else
		{
			break;
		}
	}
	return columns;
}

std::optional<Fence> openingFence(QStringView line)
{
	const QStringView content = line.trimmed();
	const bool isFenceChar = !content.isEmpty() && (content.front() == u'`' || content.front() == u'~');
	if(!isFenceChar)
	{
		return std::nullopt;
	}
	const QChar marker = content.front();
	const qsizetype length = runLength(content, 0, marker);
	// The info string of a backtick fence has no backtick; otherwise this is a code span.
	const bool backtickInInfo = marker == u'`' && content.mid(length).contains(u'`');
	if(length < MinFenceLength || backtickInInfo)
	{
		return std::nullopt;
	}
	return Fence{marker, length};
}

bool closesFence(QStringView line, const Fence& fence)
{
	const QStringView content = line.trimmed();
	const qsizetype length = runLength(content, 0, fence.marker);
	return length >= fence.length && length == content.size();
}

// The length of the bullet (-, * or +) that starts `content`, or 0.
qsizetype bulletMarkerLength(QStringView content)
{
	const bool isBulletMarker = !content.isEmpty() && (content.front() == u'-' || content.front() == u'*' || content.front() == u'+');
	return isBulletMarker ? 1 : 0;
}

// The length of the number and its delimiter (`1.` or `1)`) that start `content`, or 0.
qsizetype numberedMarkerLength(QStringView content)
{
	qsizetype digits = 0;
	while(digits < content.size() && content.at(digits).isDigit())
	{
		++digits;
	}
	if(digits == 0 || digits == content.size())
	{
		return 0;
	}
	const QChar delimiter = content.at(digits);
	const bool isNumberDelimiter = delimiter == u'.' || delimiter == u')';
	return isNumberDelimiter ? digits + 1 : 0;
}

// The column at which the content of the list item that starts `line` begins, or -1 when it
// starts none.
qsizetype listContentColumn(QStringView line)
{
	const QStringView content = line.trimmed();
	const qsizetype bullet = bulletMarkerLength(content);
	const qsizetype markerLength = bullet > 0 ? bullet : numberedMarkerLength(content);
	if(markerLength == 0)
	{
		return -1;
	}
	if(markerLength < content.size())
	{
		const QChar after = content.at(markerLength);
		const bool followedBySpace = after == u' ' || after == u'\t';
		if(!followedBySpace)
		{
			return -1;
		}
	}
	return indentOf(line) + markerLength + 1;
}

// Whether the Markdown renderer makes a picture of `markdown`. Parsing loads nothing: pictures
// are fetched when a document is drawn.
bool rendersImage(const QString& markdown)
{
	if(!qobject_cast<QGuiApplication*>(QCoreApplication::instance()))
		return true; // the renderer needs one; without it, assume the worst
	QTextDocument document;
	document.setMarkdown(markdown);
	for(QTextBlock block = document.begin(); block.isValid(); block = block.next())
	{
		for(QTextBlock::iterator it = block.begin(); !it.atEnd(); ++it)
		{
			if(it.fragment().charFormat().isImageFormat())
				return true;
		}
	}
	return false;
}

// A stretch of the text that is either code, which stays as it is, or running text.
struct Segment
{
	qsizetype start;
	qsizetype end;
	bool code;
};

void addSegment(QList<Segment>& segments, qsizetype start, qsizetype end, bool code)
{
	if(!segments.isEmpty() && segments.last().code == code)
	{
		segments.last().end = end;
		return;
	}
	segments.append({start, end, code});
}

// Splits the text into fenced and indented code and everything else, line by line. An unclosed
// fence runs to the end, as it does while the model is still writing it.
QList<Segment> splitCode(QStringView markdown)
{
	QList<Segment> segments;
	std::optional<Fence> fence;
	qsizetype listColumn = -1; // content column of the list item the text is in
	bool afterBlank = true;
	bool afterCode = false; // the last non-blank line was indented code

	qsizetype start = 0;
	while(start < markdown.size())
	{
		qsizetype end = markdown.indexOf(u'\n', start);
		end = end < 0 ? markdown.size() : end + 1;
		const QStringView line = markdown.sliced(start, end - start);

		if(fence)
		{
			addSegment(segments, start, end, true);
			if(closesFence(line, *fence))
			{
				fence.reset();
			}
		}
		else if(line.trimmed().isEmpty())
		{
			addSegment(segments, start, end, false);
			afterBlank = true;
		}
		else
		{
			const qsizetype indent = indentOf(line);
			if(indent < listColumn)
			{
				listColumn = -1;
			}
			const qsizetype relative = indent - std::max<qsizetype>(listColumn, 0);
			const bool startsIndentedCode = relative >= IndentedCodeIndent && (afterBlank || afterCode);
			const std::optional<Fence> opening = relative <= MaxFenceIndent ? openingFence(line) : std::nullopt;
			if(startsIndentedCode)
			{
				addSegment(segments, start, end, true);
				afterCode = true;
			}
			else if(opening)
			{
				fence = opening;
				addSegment(segments, start, end, true);
				afterCode = false;
			}
			else
			{
				addSegment(segments, start, end, false);
				afterCode = false;
				listColumn = std::max(listContentColumn(line), listColumn);
			}
			afterBlank = false;
		}
		start = end;
	}
	return segments;
}

struct CodePointRange
{
	char32_t start;
	char32_t end;
};

// Sorted inclusive Unicode 18 CJK ranges matching tats-u/markdown-cjk-friendly (ranges.md).
constexpr CodePointRange CjkRanges[] = {
	{0x1100, 0x11FF},   {0x20A9, 0x20A9},   {0x2329, 0x232A},   {0x2630, 0x2637},
	{0x268A, 0x268F},   {0x2E80, 0x2E99},   {0x2E9B, 0x2EF3},   {0x2F00, 0x2FD5},
	{0x2FF0, 0x303E},   {0x3041, 0x3096},   {0x3099, 0x30FF},   {0x3105, 0x312F},
	{0x3131, 0x318E},   {0x3190, 0x31E5},   {0x31EF, 0x321E},   {0x3220, 0x3247},
	{0x3250, 0xA48C},   {0xA490, 0xA4C6},   {0xA960, 0xA97C},   {0xAC00, 0xD7A3},
	{0xD7B0, 0xD7C6},   {0xD7CB, 0xD7FB},   {0xF900, 0xFAFF},   {0xFE10, 0xFE19},
	{0xFE30, 0xFE52},   {0xFE54, 0xFE66},   {0xFE68, 0xFE6B},   {0xFF01, 0xFFBE},
	{0xFFC2, 0xFFC7},   {0xFFCA, 0xFFCF},   {0xFFD2, 0xFFD7},   {0xFFDA, 0xFFDC},
	{0xFFE0, 0xFFE6},   {0xFFE8, 0xFFEE},   {0x16FE0, 0x16FE4}, {0x16FF0, 0x16FF6},
	{0x17000, 0x18CDA}, {0x18CFF, 0x18D20}, {0x18D80, 0x18DF2}, {0x18E00, 0x19191},
	{0x191A0, 0x191D2}, {0x1AFF0, 0x1AFF3}, {0x1AFF5, 0x1AFFB}, {0x1AFFD, 0x1AFFE},
	{0x1B000, 0x1B128}, {0x1B132, 0x1B132}, {0x1B150, 0x1B152}, {0x1B155, 0x1B155},
	{0x1B164, 0x1B168}, {0x1B170, 0x1B2FB}, {0x1D300, 0x1D356}, {0x1D360, 0x1D376},
	{0x1F1AE, 0x1F1AE}, {0x1F200, 0x1F200}, {0x1F202, 0x1F202}, {0x1F210, 0x1F219},
	{0x1F21B, 0x1F22E}, {0x1F230, 0x1F231}, {0x1F237, 0x1F237}, {0x1F23B, 0x1F23B},
	{0x1F240, 0x1F248}, {0x1F260, 0x1F265}, {0x1F7DA, 0x1F7DA}, {0x20000, 0x3FFFD},
};

struct PrevCodePoint
{
	char32_t cp;
	qsizetype startPos;
};

struct NextCodePoint
{
	char32_t cp;
	qsizetype endPos;
};

PrevCodePoint prevCodePoint(QStringView text, qsizetype pos)
{
	if(pos <= 0)
	{
		return {U'\n', 0};
	}
	const QChar low = text.at(pos - 1);
	if(low.isLowSurrogate() && pos >= 2 && text.at(pos - 2).isHighSurrogate())
	{
		return {QChar::surrogateToUcs4(text.at(pos - 2), low), pos - 2};
	}
	return {low.unicode(), pos - 1};
}

NextCodePoint nextCodePoint(QStringView text, qsizetype pos)
{
	if(pos >= text.size())
	{
		return {U'\n', pos};
	}
	const QChar high = text.at(pos);
	if(high.isHighSurrogate() && pos + 1 < text.size() && text.at(pos + 1).isLowSurrogate())
	{
		return {QChar::surrogateToUcs4(high, text.at(pos + 1)), pos + 2};
	}
	return {high.unicode(), pos + 1};
}

bool isCjkCodePoint(char32_t cp)
{
	if(cp < 0x1100)
	{
		return false;
	}
	const auto it = std::upper_bound(
		std::begin(CjkRanges),
		std::end(CjkRanges),
		cp,
		[](char32_t value, const CodePointRange& range) { return value < range.start; });
	if(it == std::begin(CjkRanges))
	{
		return false;
	}
	return cp <= std::prev(it)->end;
}

bool isIdeographicVS(char32_t cp)
{
	return cp >= 0xE0100 && cp <= 0xE01EF;
}

bool isNonEmojiGeneralUseVS(char32_t cp)
{
	return cp >= 0xFE00 && cp <= 0xFE0E;
}

constexpr char32_t FullwidthFormVS = 0xFE01;
constexpr char32_t LeftSingleQuote = 0x2018;
constexpr char32_t RightSingleQuote = 0x2019;
constexpr char32_t LeftDoubleQuote = 0x201C;
constexpr char32_t RightDoubleQuote = 0x201D;

bool isAmbiguousQuote(char32_t cp)
{
	return cp == LeftSingleQuote || cp == RightSingleQuote || cp == LeftDoubleQuote || cp == RightDoubleQuote;
}

bool isCjkAmbiguousPunctuation(char32_t base, char32_t vs)
{
	return vs == FullwidthFormVS && isAmbiguousQuote(base);
}

bool isUnicodeWhitespace(char32_t cp)
{
	return cp == U' ' || cp == U'\t' || cp == U'\n' || cp == U'\r' || cp == U'\f' || cp == U'\v'
	       || QChar::category(cp) == QChar::Separator_Space;
}

bool isAsciiPunct(char32_t cp)
{
	return (cp >= 0x21 && cp <= 0x2F)
	       || (cp >= 0x3A && cp <= 0x40)
	       || (cp >= 0x5B && cp <= 0x60)
	       || (cp >= 0x7B && cp <= 0x7E);
}

bool isUnicodePunct(char32_t cp)
{
	return isAsciiPunct(cp) || QChar::isPunct(cp) || QChar::isSymbol(cp);
}

bool mayNeedCjkEmphasis(QStringView text)
{
	if(!text.contains(u'*') && !text.contains(u"~~"_s))
	{
		return false;
	}
	return std::any_of(text.begin(), text.end(), [](QChar ch) { return ch.unicode() >= 0x80; });
}

qsizetype linkRefDefLineEnd(QStringView text, qsizetype lineStart)
{
	qsizetype pos = lineStart;
	qsizetype spaces = 0;
	while(pos < text.size() && text.at(pos) == u' ' && spaces < 3)
	{
		++pos;
		++spaces;
	}
	if(pos >= text.size() || text.at(pos) != u'[')
	{
		return -1;
	}
	++pos;
	bool hasNonSpace = false;
	while(pos < text.size())
	{
		const QChar ch = text.at(pos);
		if(ch == u'\\' && pos + 1 < text.size() && isAsciiPunct(text.at(pos + 1).unicode()))
		{
			hasNonSpace = true;
			pos += 2;
			continue;
		}
		if(ch == u'[' || ch == u'\n')
		{
			return -1;
		}
		if(ch == u']')
		{
			break;
		}
		if(!ch.isSpace())
		{
			hasNonSpace = true;
		}
		++pos;
	}
	if(!hasNonSpace || pos + 1 >= text.size() || text.at(pos) != u']' || text.at(pos + 1) != u':')
	{
		return -1;
	}
	pos += 2;
	while(pos < text.size() && (text.at(pos) == u' ' || text.at(pos) == u'\t'))
	{
		++pos;
	}
	if(pos >= text.size() || text.at(pos) == u'\n')
	{
		return -1;
	}
	const qsizetype eol = text.indexOf(u'\n', pos);
	return eol < 0 ? text.size() : eol;
}

bool onlyWhitespace(QStringView slice)
{
	return std::all_of(slice.begin(), slice.end(), [](QChar ch) { return ch == u' ' || ch == u'\t' || ch == u'\n'; });
}

qsizetype linkDestinationEnd(QStringView text, qsizetype openParenPos)
{
	qsizetype pos = openParenPos + 1;
	int parenDepth = 1;
	bool inAngle = false;
	QChar quoteChar;
	bool afterNewline = false;

	while(pos < text.size())
	{
		const QChar ch = text.at(pos);
		if(ch == u'\\' && pos + 1 < text.size() && isAsciiPunct(text.at(pos + 1).unicode()))
		{
			afterNewline = false;
			pos += 2;
			continue;
		}
		if(ch == u'\n')
		{
			if(afterNewline || inAngle)
			{
				return -1;
			}
			afterNewline = true;
			++pos;
			continue;
		}
		if(ch != u' ' && ch != u'\t')
		{
			afterNewline = false;
		}
		if(!quoteChar.isNull())
		{
			if(ch == quoteChar)
			{
				quoteChar = {};
			}
			++pos;
			continue;
		}
		if(inAngle)
		{
			if(ch == u'>')
			{
				inAngle = false;
			}
			else if(ch == u'<')
			{
				return -1;
			}
			++pos;
			continue;
		}
		if(ch == u'<' && parenDepth == 1 && onlyWhitespace(text.sliced(openParenPos + 1, pos - openParenPos - 1)))
		{
			inAngle = true;
			++pos;
			continue;
		}
		if(ch == u'"' || ch == u'\'')
		{
			quoteChar = ch;
		}
		else if(ch == u'(')
		{
			++parenDepth;
		}
		else if(ch == u')')
		{
			--parenDepth;
			if(parenDepth == 0)
			{
				return pos + 1;
			}
		}
		++pos;
	}
	return -1;
}

bool isAsciiAlnum(QChar ch)
{
	const char16_t u = ch.unicode();
	return (u >= u'a' && u <= u'z') || (u >= u'A' && u <= u'Z') || (u >= u'0' && u <= u'9');
}

qsizetype bareUrlEnd(QStringView text, qsizetype pos)
{
	if(pos > 0 && isAsciiAlnum(text.at(pos - 1)))
	{
		return -1;
	}
	const QStringView tail = text.sliced(pos);
	qsizetype prefixLen = 0;
	if(tail.startsWith(u"https://"_s, Qt::CaseInsensitive))
	{
		prefixLen = 8;
	}
	else if(tail.startsWith(u"http://"_s, Qt::CaseInsensitive) || tail.startsWith(u"mailto:"_s, Qt::CaseInsensitive))
	{
		prefixLen = 7;
	}
	else
	{
		return -1;
	}
	qsizetype end = pos + prefixLen;
	int parenDepth = 0;
	while(end < text.size())
	{
		const QChar ch = text.at(end);
		if(ch.isSpace() || ch.unicode() >= 0x7F || ch == u'<' || ch == u'>' || ch == u'"')
		{
			break;
		}
		if(ch == u'(')
		{
			++parenDepth;
		}
		else if(ch == u')')
		{
			if(parenDepth == 0)
			{
				break;
			}
			--parenDepth;
		}
		++end;
	}
	return end > pos + prefixLen ? end : -1;
}

bool isPrevCjkContext(QStringView text, const PrevCodePoint& prev1)
{
	if(isCjkCodePoint(prev1.cp))
	{
		return true;
	}
	if(isNonEmojiGeneralUseVS(prev1.cp) || isIdeographicVS(prev1.cp))
	{
		const PrevCodePoint prev2 = prevCodePoint(text, prev1.startPos);
		if(!isUnicodeWhitespace(prev2.cp))
		{
			return isCjkCodePoint(prev2.cp) || isCjkAmbiguousPunctuation(prev2.cp, prev1.cp);
		}
	}
	return false;
}

bool isNextCjkContext(const NextCodePoint& next1)
{
	return isCjkCodePoint(next1.cp);
}

// Injects CjkEmphasisSentinel before or after `*` / `~~` runs where CommonMark 0.31.2 differs
// from CJK-friendly emphasis (tats-u/markdown-cjk-friendly) so MD4C computes (T, T) flanking.
QString applyCjkFriendlyEmphasis(QStringView text)
{
	QString out;
	out.reserve(text.size() + 16);
	qsizetype i = 0;
	while(i < text.size())
	{
		if(i == 0 || text.at(i - 1) == u'\n')
		{
			const qsizetype refEnd = linkRefDefLineEnd(text, i);
			if(refEnd >= 0)
			{
				out += QStringView(text).sliced(i, refEnd - i);
				i = refEnd;
				continue;
			}
		}
		const QChar ch = text.at(i);
		if(ch == u'\\' && i + 1 < text.size() && isAsciiPunct(text.at(i + 1).unicode()))
		{
			out += QStringView(text).sliced(i, 2);
			i += 2;
			continue;
		}
		if(ch == u'`')
		{
			const qsizetype fenceLen = runLength(text, i, u'`');
			const qsizetype spanEnd = codeSpanEnd(text, i, fenceLen, false);
			const qsizetype end = spanEnd >= 0 ? spanEnd : i + fenceLen;
			out += QStringView(text).sliced(i, end - i);
			i = end;
			continue;
		}
		if(ch == u']' && i + 1 < text.size() && text.at(i + 1) == u'(')
		{
			const qsizetype destEnd = linkDestinationEnd(text, i + 1);
			if(destEnd >= 0)
			{
				out += QStringView(text).sliced(i, destEnd - i);
				i = destEnd;
				continue;
			}
		}
		if(ch == u'h' || ch == u'H' || ch == u'm' || ch == u'M')
		{
			const qsizetype urlEnd = bareUrlEnd(text, i);
			if(urlEnd >= 0)
			{
				out += QStringView(text).sliced(i, urlEnd - i);
				i = urlEnd;
				continue;
			}
		}
		if(ch == u'*' || ch == u'~')
		{
			const qsizetype runLen = runLength(text, i, ch);
			const qsizetype runEnd = i + runLen;
			if(ch == u'~' && runLen != 2)
			{
				out += QStringView(text).sliced(i, runLen);
				i = runEnd;
				continue;
			}
			const PrevCodePoint prev1 = prevCodePoint(text, i);
			const NextCodePoint next1 = nextCodePoint(text, runEnd);
			if(isUnicodeWhitespace(prev1.cp) || isUnicodeWhitespace(next1.cp))
			{
				out += QStringView(text).sliced(i, runLen);
				i = runEnd;
				continue;
			}
			const bool isEitherCjk = isPrevCjkContext(text, prev1) || isNextCjkContext(next1);
			const bool md4cPrevIsPunct = isUnicodePunct(prev1.cp);
			const bool nextIsPunct = isUnicodePunct(next1.cp);
			if(isEitherCjk && !md4cPrevIsPunct && nextIsPunct)
			{
				out += CjkEmphasisSentinel;
				out += QStringView(text).sliced(i, runLen);
			}
			else if(isEitherCjk && md4cPrevIsPunct && !nextIsPunct)
			{
				out += QStringView(text).sliced(i, runLen);
				out += CjkEmphasisSentinel;
			}
			else
			{
				out += QStringView(text).sliced(i, runLen);
			}
			i = runEnd;
			continue;
		}
		out += ch;
		++i;
	}
	return out;
}

QString renderMarkdownDisplay(const QString& markdown, QList<InlineMathSpan>* spansOut)
{
	const bool allowCjkEmphasis = !markdown.contains(CjkEmphasisSentinel);
	QString out;
	out.reserve(markdown.size());
	for(const Segment& segment : splitCode(markdown))
	{
		const QStringView part = QStringView(markdown).sliced(segment.start, segment.end - segment.start);
		if(segment.code)
		{
			out += part;
			continue;
		}
		QString inlinePart = displayInline(part, spansOut);
		if(allowCjkEmphasis && mayNeedCjkEmphasis(inlinePart))
		{
			inlinePart = applyCjkFriendlyEmphasis(inlinePart);
		}
		out += inlinePart;
	}
	// What is left of image syntax is in code, as far as the analysis above can tell. The renderer has
	// the last word on that: if it still makes a picture of it, nothing stays.
	if(out.contains(u"!["_s) && rendersImage(out))
		return out.replace(u"!["_s, u"!\\["_s);
	return out;
}

} // namespace

QString markdownForDisplay(const QString& markdown)
{
	return renderMarkdownDisplay(markdown, nullptr);
}

PreparedInlineMath prepareInlineMath(const QString& markdown)
{
	if(!markdown.contains(u'$') && !markdown.contains(u"\\("_s))
	{
		return {};
	}
	if(markdown.contains(QChar(0xE000)) || markdown.contains(QChar(0xE001)))
	{
		return {};
	}
	PreparedInlineMath prepared;
	prepared.markedMarkdown = renderMarkdownDisplay(markdown, &prepared.spans);
	if(prepared.spans.isEmpty())
	{
		prepared.markedMarkdown.clear();
	}
	return prepared;
}

void stripCjkEmphasisSentinel(QTextDocument* document, const QString& sourceMarkdown)
{
	if(!document || sourceMarkdown.contains(CjkEmphasisSentinel))
	{
		return;
	}
	QList<int> positions;
	for(QTextBlock block = document->begin(); block.isValid(); block = block.next())
	{
		for(QTextBlock::iterator it = block.begin(); !it.atEnd(); ++it)
		{
			const QTextFragment fragment = it.fragment();
			const QString text = fragment.text();
			const int basePos = fragment.position();
			qsizetype idx = text.indexOf(CjkEmphasisSentinel);
			while(idx >= 0)
			{
				positions.append(basePos + static_cast<int>(idx));
				idx = text.indexOf(CjkEmphasisSentinel, idx + 1);
			}
		}
	}
	if(positions.isEmpty())
	{
		return;
	}
	QTextCursor cursor(document);
	cursor.beginEditBlock();
	for(qsizetype i = positions.size() - 1; i >= 0; --i)
	{
		cursor.setPosition(positions.at(i));
		cursor.deleteChar();
	}
	cursor.endEditBlock();
}

PreparedMarkdown prepareMarkdown(QStringView markdown, bool cjkEmphasis, bool mathPlaceholders)
{
	PreparedMarkdown prepared;
	prepared.text.reserve(markdown.size());
	for(const Segment& segment : splitCode(markdown))
	{
		const QStringView part = markdown.sliced(segment.start, segment.end - segment.start);
		if(segment.code)
		{
			prepared.text += part;
			continue;
		}
		QString inlinePart = prepareInlineSegment(part, mathPlaceholders, prepared.inlineMath);
		if(cjkEmphasis && mayNeedCjkEmphasis(inlinePart))
		{
			inlinePart = applyCjkFriendlyEmphasis(inlinePart);
		}
		prepared.text += inlinePart;
	}
	return prepared;
}

} // namespace refgui::session
