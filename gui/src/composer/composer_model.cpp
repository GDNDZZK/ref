#include "composer/composer_model.h"

#include "client/result.h"
#include "compose/image_file.h"
#include "workspace/command_registry.h"
#include "workspace/session_directory.h"
#include "workspace/toast_text.h"

#include <QBuffer>
#include <QClipboard>
#include <QCoreApplication>
#include <QFileInfo>
#include <QGuiApplication>
#include <QImage>
#include <QLoggingCategory>
#include <QMimeData>
#include <QPointer>
#include <QRegularExpression>
#include <QSet>
#include <QVariantMap>

#include <algorithm>
using namespace Qt::StringLiterals;

namespace refgui::composer
{
namespace
{

Q_LOGGING_CATEGORY(lcComposer, "refgui.composer")

const QString ShellPrefix = u"!"_s;
const QString PngMime = u"image/png"_s;
const QString PastedImageName = u"clipboard.png"_s;

QString localizedBuiltinAgentDescription(const QString& name, const QString& description)
{
	const QString trimmed = description.trimmed();
	if(name == u"build"_s)
	{
		if(trimmed == u"Default agent with full tool access."_s)
		{
			return QCoreApplication::translate("AgentsDialog", "Default agent with full tool access.");
		}
		return description;
	}
	if(name == u"plan"_s)
	{
		if(trimmed == u"Analysis and planning; can only create or edit Markdown (.md) files."_s)
		{
			return QCoreApplication::translate("AgentsDialog", "Analysis and planning; can only create or edit Markdown (.md) files.");
		}
		return description;
	}
	if(name == u"general"_s)
	{
		if(trimmed == u"General-purpose agent for multi-step tasks; runs in its own session."_s)
		{
			return QCoreApplication::translate("AgentsDialog", "General-purpose agent for multi-step tasks; runs in its own session.");
		}
		return description;
	}
	if(name == u"explore"_s)
	{
		if(trimmed == u"Fast read-only agent for finding files, searching code, and answering codebase questions."_s)
		{
			return QCoreApplication::translate("AgentsDialog", "Fast read-only agent for finding files, searching code, and answering codebase questions.");
		}
		return description;
	}
	if(name == u"ref"_s)
	{
		if(trimmed == u"Configures and updates ref itself: manages ref.json, profiles.json & remote subscriptions, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates."_s
		   || trimmed == u"Configures and updates ref itself: manages ref.json, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates."_s)
		{
			return QCoreApplication::translate(
				"AgentsDialog",
				"Configures and updates ref itself: manages ref.json, profiles.json & remote subscriptions, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates.");
		}
		return description;
	}
	if(name == u"compaction"_s)
	{
		if(trimmed == u"Summarizes the conversation when the context is compacted (/compact, automatic)."_s)
		{
			return QCoreApplication::translate("AgentsDialog", "Summarizes the conversation when the context is compacted (/compact, automatic).");
		}
		return description;
	}
	return description;
}

QList<proto::ImageData> imageData(const QList<proto::NamedImage>& images)
{
	QList<proto::ImageData> result;
	for(const proto::NamedImage& image : images)
	{
		result.append({.mime = image.mime, .data = image.data});
	}
	return result;
}

bool isAsciiDriveLetter(QChar c)
{
	return (c >= u'a' && c <= u'z') || (c >= u'A' && c <= u'Z');
}

bool isBareDrive(const QString& query)
{
	return query.size() == 2 && isAsciiDriveLetter(query[0]) && query[1] == u':';
}

struct SplitPath
{
	QString dirToRequest;
	QString typedPrefix;
	QString leafPrefix;
	QChar separator = u'/';
};

SplitPath splitPathQuery(const QString& query)
{
	if(query == u"~"_s)
	{
		return {.dirToRequest = u"~"_s, .typedPrefix = u"~/"_s, .leafPrefix = {}, .separator = u'/'};
	}
	if(isBareDrive(query))
	{
		const QString root = query + u'\\';
		return {.dirToRequest = root, .typedPrefix = root, .leafPrefix = {}, .separator = u'\\'};
	}
	const qsizetype slash = std::max(query.lastIndexOf(u'/'), query.lastIndexOf(u'\\'));
	if(slash < 0)
	{
		return {.dirToRequest = u"."_s, .typedPrefix = {}, .leafPrefix = query, .separator = u'/'};
	}
	const QChar sep = query[slash];
	const QString prefix = query.left(slash + 1);
	QString dir = prefix;
	if(prefix == u"./"_s || prefix == u".\\"_s)
	{
		dir = u"."_s;
	}
	else if(prefix == u"~/"_s || prefix == u"~\\"_s)
	{
		dir = u"~"_s;
	}
	return {.dirToRequest = dir, .typedPrefix = prefix, .leafPrefix = query.mid(slash + 1), .separator = sep};
}

QString sessionTokenValue(const proto::SessionInfo& info, bool uniqueName)
{
	const bool canUseName = uniqueName && !info.name.isEmpty() && !std::ranges::any_of(info.name, [](QChar c) { return c.isSpace(); });
	return canUseName ? info.name : info.id;
}

QString sessionDetail(const proto::SessionInfo& info)
{
	if(const QString title = refgui::workspace::oneLine(info.title); !title.isEmpty())
	{
		return title;
	}
	return info.cwd;
}

bool shellArgTrailingSpace(const QString& value)
{
	if(value.isEmpty())
	{
		return false;
	}
	const QChar last = value.back();
	return last != u'/' && last != u'\\' && last != u'=' && last != u':';
}

QString unquoteGoalPrefix(const QString& raw)
{
	if(raw.isEmpty())
	{
		return {};
	}
	const QChar first = raw.front();
	if(first != u'"' && first != u'\'')
	{
		return raw;
	}
	QString inner = raw.mid(1);
	if(inner.endsWith(first))
	{
		inner.chop(1);
	}
	return inner;
}

QString quoteGoalPath(const QString& path, bool isDir)
{
	const bool needsQuote = std::ranges::any_of(path, [](QChar c) { return c.isSpace(); });
	if(!needsQuote)
	{
		return path;
	}
	const QChar quote = path.contains(u'"') ? u'\'' : u'"';
	return isDir ? (quote + path) : (quote + path + quote);
}

QStringList splitGoalPrefixTokens(QStringView prefix)
{
	QStringList tokens;
	qsizetype i = 0;
	const qsizetype n = prefix.size();
	while(i < n)
	{
		while(i < n && prefix[i].isSpace())
		{
			++i;
		}
		if(i >= n)
		{
			break;
		}
		const qsizetype start = i;
		QChar quote{};
		while(i < n)
		{
			const QChar ch = prefix[i];
			if(!quote.isNull())
			{
				++i;
				if(ch == quote)
				{
					break;
				}
				continue;
			}
			if(ch.isSpace())
			{
				break;
			}
			if(ch == u'"' || ch == u'\'')
			{
				quote = ch;
			}
			++i;
		}
		tokens.append(unquoteGoalPrefix(prefix.mid(start, i - start).toString()));
	}
	return tokens;
}

QStringList goalPrefixTokensBefore(const QString& text, qsizetype targetStart)
{
	qsizetype pos = 0;
	while(pos < text.size() && text[pos].isSpace())
	{
		++pos;
	}
	while(pos < text.size() && !text[pos].isSpace())
	{
		++pos;
	}
	if(targetStart <= pos)
	{
		return {};
	}
	return splitGoalPrefixTokens(QStringView(text).mid(pos, targetStart - pos));
}

using CommandSpan = ComposerModel::CommandSpan;

struct TextEditRange
{
	qsizetype start = 0;
	qsizetype prevEnd = 0;
	qsizetype nextEnd = 0;
};

TextEditRange computeTextEdit(const QString& prevText, const QString& nextText, qsizetype nextCursor)
{
	const qsizetype prevLen = prevText.size();
	const qsizetype nextLen = nextText.size();
	if(nextCursor >= 0 && nextCursor <= nextLen)
	{
		if(nextLen > prevLen)
		{
			const qsizetype inserted = nextLen - prevLen;
			const qsizetype editStart = nextCursor - inserted;
			if(editStart >= 0
			   && QStringView(prevText).left(editStart) == QStringView(nextText).left(editStart)
			   && QStringView(prevText).mid(editStart) == QStringView(nextText).mid(nextCursor))
			{
				return {.start = editStart, .prevEnd = editStart, .nextEnd = nextCursor};
			}
		}
		else if(nextLen < prevLen)
		{
			const qsizetype removed = prevLen - nextLen;
			if(QStringView(prevText).left(nextCursor) == QStringView(nextText).left(nextCursor)
			   && QStringView(prevText).mid(nextCursor + removed) == QStringView(nextText).mid(nextCursor))
			{
				return {.start = nextCursor, .prevEnd = nextCursor + removed, .nextEnd = nextCursor};
			}
		}
	}

	qsizetype prefix = 0;
	while(prefix < prevLen && prefix < nextLen && prevText[prefix] == nextText[prefix])
	{
		++prefix;
	}
	qsizetype suffix = 0;
	while(suffix < prevLen - prefix && suffix < nextLen - prefix && prevText[prevLen - 1 - suffix] == nextText[nextLen - 1 - suffix])
	{
		++suffix;
	}
	return {.start = prefix, .prevEnd = prevLen - suffix, .nextEnd = nextLen - suffix};
}

QList<CommandSpan> shiftSpansForRangeEdit(const QList<CommandSpan>& spans, qsizetype editStart, qsizetype prevEditEnd, qsizetype replacementLength)
{
	const qsizetype delta = replacementLength - (prevEditEnd - editStart);
	QList<CommandSpan> shifted;
	shifted.reserve(spans.size());
	for(const CommandSpan& span : spans)
	{
		if(span.end <= editStart)
		{
			shifted.append(span);
		}
		else if(span.start >= prevEditEnd)
		{
			shifted.append({.start = span.start + delta, .end = span.end + delta, .name = span.name});
		}
	}
	return shifted;
}

QList<CommandSpan> normalizeCommandSpans(const QString& text, QList<CommandSpan> spans)
{
	if(spans.isEmpty() || text.isEmpty())
	{
		return {};
	}
	std::ranges::sort(spans, [](const CommandSpan& a, const CommandSpan& b) {
		return a.start != b.start ? a.start < b.start : a.end < b.end;
	});
	QList<CommandSpan> result;
	result.reserve(spans.size());
	qsizetype prevEnd = 0;
	for(const CommandSpan& span : spans)
	{
		if(span.name.isEmpty() || span.start < prevEnd || span.start < 0 || span.end > text.size())
		{
			continue;
		}
		const QString expected = u"/"_s + span.name;
		if(span.end - span.start != expected.size() || QStringView(text).mid(span.start, expected.size()) != expected)
		{
			continue;
		}
		result.append(span);
		prevEnd = span.end;
	}
	return result;
}

QList<CommandSpan> syncCommandSpans(const QString& prevText, const QString& nextText, const QList<CommandSpan>& spans, qsizetype nextCursor = -1)
{
	if(spans.isEmpty())
	{
		return {};
	}
	if(prevText == nextText)
	{
		return normalizeCommandSpans(nextText, spans);
	}
	const TextEditRange edit = computeTextEdit(prevText, nextText, nextCursor);
	return normalizeCommandSpans(nextText, shiftSpansForRangeEdit(spans, edit.start, edit.prevEnd, edit.nextEnd - edit.start));
}

QList<CommandSpan> adjustRestoredSpansForImageRenumber(const QString& originalText, QStringView restoredTail, const QList<CommandSpan>& spans)
{
	if(spans.isEmpty())
	{
		return {};
	}
	static const QRegularExpression imageToken(uR"(\[Image \d+\])"_s);
	struct ShiftPoint
	{
		qsizetype origEnd = 0;
		qsizetype delta = 0;
	};
	QList<ShiftPoint> shifts;
	auto origIt = imageToken.globalMatch(originalText);
	auto restIt = imageToken.globalMatchView(restoredTail);
	qsizetype cumDelta = 0;
	while(origIt.hasNext() && restIt.hasNext())
	{
		const auto origMatch = origIt.next();
		const auto restMatch = restIt.next();
		const qsizetype diff = restMatch.capturedLength() - origMatch.capturedLength();
		if(diff != 0)
		{
			cumDelta += diff;
			shifts.append({.origEnd = origMatch.capturedEnd(), .delta = cumDelta});
		}
	}
	QList<CommandSpan> adjusted;
	adjusted.reserve(spans.size());
	for(const CommandSpan& span : spans)
	{
		qsizetype delta = 0;
		for(const ShiftPoint& pt : shifts)
		{
			if(pt.origEnd <= span.start)
			{
				delta = pt.delta;
			}
		}
		adjusted.append({.start = span.start + delta, .end = span.end + delta, .name = span.name});
	}
	return adjusted;
}

} // namespace
ComposerModel::ComposerModel(const workspace::BackendConfig& config,
                             session::SessionController& controller,
                             compose::PromptHistory& history,
                             QObject* parent,
                             const workspace::SessionDirectory* directory)
	: QObject(parent)
	, m_config(config)
	, m_controller(controller)
	, m_history(history)
	, m_browser(history)
{
	m_fileTimer.setSingleShot(true);
	m_fileTimer.setInterval(FileSearchDelay);
	connect(&m_fileTimer, &QTimer::timeout, this, [this] {
		if(m_target.kind == compose::CompletionTarget::Kind::CommandArg && m_target.command == u"goal"_s)
		{
			findGoalFiles(m_pendingGoalFileQuery, m_fileSerial);
			return;
		}
		findFiles(m_target.query, m_fileSerial);
	});

	m_dirTimer.setSingleShot(true);
	connect(&m_dirTimer, &QTimer::timeout, this, [this] {
		findDirs(m_controller.info().cwd, m_pendingDir, m_pendingIncludeFiles, m_dirSerial);
	});

	m_binTimer.setSingleShot(true);
	connect(&m_binTimer, &QTimer::timeout, this, [this] { findBinaries(m_target.query, m_binSerial); });

	m_shellArgTimer.setSingleShot(true);
	connect(&m_shellArgTimer, &QTimer::timeout, this, [this] {
		if(m_shellArgPendingPrefix)
		{
			findShellArg(*m_shellArgPendingPrefix, m_shellArgPendingCursor, m_shellArgPendingQuery, m_shellArgSerial);
		}
	});

	m_interruptTimer.setSingleShot(true);
	m_interruptTimer.setInterval(DefaultInterruptWindow);
	connect(&m_interruptTimer, &QTimer::timeout, this, &ComposerModel::interruptArmedChanged);

	connect(&m_controller, &session::SessionController::queueChanged, this, [this] {
		const int before = m_queue.rowCount();
		m_queue.setMessages(m_controller.queued());
		if(m_queue.rowCount() != before)
		{
			emit queueCountChanged();
		}
	});
	connect(&m_controller, &session::SessionController::infoChanged, this, [this] {
		emit labelsChanged();
		if(m_target.kind != compose::CompletionTarget::Kind::None)
		{
			updateCompletion();
		}
	});
	connect(&m_controller, &session::SessionController::turnInProgressChanged, this, [this] {
		if(!m_controller.isTurnInProgress())
		{
			disarmInterrupt();
		}
	});
	connect(&m_controller, &session::SessionController::connectionChanged, this, &ComposerModel::readyChanged);
	connect(&m_config, &workspace::BackendConfig::changed, this, [this] {
		emit labelsChanged();
		if(m_target.kind == compose::CompletionTarget::Kind::CommandArg)
		{
			updateCompletion();
		}
	});
	setSessionDirectory(directory);
	m_queue.setMessages(m_controller.queued());
}

void ComposerModel::setSessionDirectory(const workspace::SessionDirectory* directory)
{
	if(m_directory == directory)
	{
		return;
	}
	if(m_directory)
	{
		disconnect(m_directory, nullptr, this, nullptr);
	}
	m_directory = directory;
	if(m_directory)
	{
		const auto refreshIfSessions = [this] {
			if(m_target.kind == compose::CompletionTarget::Kind::CommandArg
			   && (m_target.command == u"sessions"_s || m_target.command == u"close-session"_s))
			{
				updateCompletion();
			}
		};
		connect(m_directory, &workspace::SessionDirectory::liveChanged, this, refreshIfSessions);
		connect(m_directory, &workspace::SessionDirectory::historyLoadedChanged, this, refreshIfSessions);
	}
}

bool ComposerModel::isReady() const
{
	return m_controller.isConnected() && m_controller.isAttached();
}

bool ComposerModel::isCompletionOpen() const
{
	return !m_completionDismissed && m_target.kind != compose::CompletionTarget::Kind::None;
}

bool ComposerModel::hasVisibleCompletion() const
{
	if(!isCompletionOpen())
	{
		return false;
	}
	using Kind = compose::CompletionTarget::Kind;
	switch(m_target.kind)
	{
	case Kind::None:
		return false;
	case Kind::Command:
	case Kind::File:
		return true;
	case Kind::CommandArg:
	case Kind::ShellCommand:
	case Kind::ShellArg:
	case Kind::ShellPath:
		return m_completions.rowCount() > 0;
	}
	Q_UNREACHABLE_RETURN(false);
}

QString ComposerModel::completionKind() const
{
	using Kind = compose::CompletionTarget::Kind;
	switch(isCompletionOpen() ? m_target.kind : Kind::None)
	{
	case Kind::None:
		return u"none"_s;
	case Kind::Command:
		return u"command"_s;
	case Kind::CommandArg:
		return u"argument"_s;
	case Kind::File:
		return u"file"_s;
	case Kind::ShellCommand:
		return u"shellCommand"_s;
	case Kind::ShellArg:
		return m_shellArgPathFallback ? u"shellPath"_s : u"shellArg"_s;
	case Kind::ShellPath:
		return u"shellPath"_s;
	}
	Q_UNREACHABLE_RETURN(u"none"_s);
}
void ComposerModel::setInterruptWindow(int milliseconds)
{
	if(milliseconds == interruptWindow())
	{
		return;
	}
	m_interruptTimer.setInterval(milliseconds);
	emit interruptWindowChanged();
}

const proto::AgentInfo* ComposerModel::agentInfo() const
{
	const auto found = std::ranges::find(m_config.config().agents, m_controller.info().agent, &proto::AgentInfo::name);
	return found == m_config.config().agents.end() ? nullptr : &*found;
}

const proto::ModelInfo* ComposerModel::modelInfo() const
{
	const proto::ModelRef& ref = m_controller.info().model;
	const auto found = std::ranges::find_if(m_config.config().models, [&](const proto::ModelInfo& model) { return model.provider == ref.provider && model.id == ref.model; });
	return found == m_config.config().models.end() ? nullptr : &*found;
}

QString ComposerModel::agentName() const
{
	return m_controller.info().agent;
}

QString ComposerModel::agentColor() const
{
	const proto::AgentInfo* agent = agentInfo();
	return agent ? agent->color.value_or(QString()) : QString();
}

int ComposerModel::agentIndex() const
{
	const proto::AgentInfo* agent = agentInfo();
	return agent ? static_cast<int>(agent - m_config.config().agents.constData()) : NoAgentIndex;
}

QString ComposerModel::modelName() const
{
	const proto::ModelInfo* model = modelInfo();
	const proto::ModelRef& ref = m_controller.info().model;
	const QString base = model ? model->name : ref.model;
	return (!ref.provider.isEmpty() && !base.isEmpty()) ? ref.provider + u'/' + base : base;
}

QString ComposerModel::modelDescription() const
{
	const proto::ModelInfo* model = modelInfo();
	if(!model)
	{
		return {};
	}
	return model->providerName + u" / "_s + model->id;
}

QString ComposerModel::variant() const
{
	return m_controller.info().model.variant.value_or(QString());
}

bool ComposerModel::variantAvailable() const
{
	const proto::ModelInfo* model = modelInfo();
	return model && !model->variants.isEmpty();
}
QVariantList ComposerModel::commandSpans() const
{
	QVariantList result;
	result.reserve(m_commandSpans.size());
	for(const CommandSpan& span : m_commandSpans)
	{
		result.append(QVariantMap{{u"start"_s, static_cast<int>(span.start)},
		                          {u"end"_s, static_cast<int>(span.end)},
		                          {u"name"_s, span.name}});
	}
	return result;
}

bool ComposerModel::isCustomCommandName(const QString& name) const
{
	return std::ranges::any_of(m_config.config().commands, [&](const proto::CommandInfo& cmd) {
		return cmd.name.compare(name, Qt::CaseInsensitive) == 0;
	});
}

void ComposerModel::emitCommandSpansIfChanged()
{
	if(m_commandSpans == m_lastEmittedCommandSpans)
	{
		return;
	}
	m_lastEmittedCommandSpans = m_commandSpans;
	emit commandSpansChanged();
}

void ComposerModel::pushSpanUndo(const QList<CommandSpan>& snapshot)
{
	m_spanUndo.append(snapshot);
	if(m_spanUndo.size() > MaxUndoSnapshots)
	{
		m_spanUndo.removeFirst();
	}
	m_spanRedo.clear();
	m_spanCoalescing = false;
}

void ComposerModel::clearSpanHistory()
{
	m_commandSpans.clear();
	m_spanUndo.clear();
	m_spanRedo.clear();
	m_spanCoalescing = false;
}

void ComposerModel::applyTextWithSpanSync(const QString& nextText,
                                          qsizetype nextCursor,
                                          std::optional<CommandSpan> addedSpan,
                                          qsizetype replaceStart,
                                          qsizetype replaceEnd)
{
	const QString prevText = m_draft.text();
	const QList<CommandSpan> prevSpans = m_commandSpans;
	const qsizetype clampedCursor = std::clamp<qsizetype>(nextCursor, 0, nextText.size());

	if(nextText != prevText)
	{
		const bool singleCharInsert = nextText.size() == prevText.size() + 1 && clampedCursor > 0
		                              && QStringView(nextText).left(clampedCursor - 1) == QStringView(prevText).left(clampedCursor - 1)
		                              && QStringView(nextText).mid(clampedCursor) == QStringView(prevText).mid(clampedCursor - 1);
		const bool isCoalescibleChar = singleCharInsert && !nextText[clampedCursor - 1].isSpace();
		const bool canCoalesce = m_spanCoalescing && isCoalescibleChar && (clampedCursor - 1) == m_spanCoalesceCursor;
		if(!canCoalesce)
		{
			pushSpanUndo(prevSpans);
		}
		else
		{
			m_spanRedo.clear();
		}
		m_spanCoalescing = isCoalescibleChar;
		m_spanCoalesceCursor = clampedCursor;
	}
	else
	{
		m_spanCoalescing = false;
	}

	m_draft.setText(nextText, clampedCursor);
	QList<CommandSpan> updated;
	if(replaceStart >= 0 && replaceEnd >= replaceStart)
	{
		const qsizetype replacementLength = nextText.size() - prevText.size() + (replaceEnd - replaceStart);
		updated = shiftSpansForRangeEdit(prevSpans, replaceStart, replaceEnd, replacementLength);
	}
	else
	{
		updated = syncCommandSpans(prevText, nextText, prevSpans, clampedCursor);
	}
	if(addedSpan)
	{
		updated.append(*addedSpan);
	}
	m_commandSpans = normalizeCommandSpans(m_draft.text(), std::move(updated));
}

void ComposerModel::edit(const QString& text, int cursor)
{
	const bool typedBang = !m_draft.shellMode() && text == ShellPrefix && m_draft.text().isEmpty();
	if(typedBang)
	{
		const bool wasShell = m_draft.shellMode();
		pushSpanUndo(m_commandSpans);
		m_commandSpans.clear();
		m_draft.setShellMode(true);
		syncShellMode(wasShell);
		changeDraft(); // the text area drops the `!`
		emit userEdited();
		return;
	}
	if(text == m_draft.text() && cursor == m_draft.cursor())
	{
		return;
	}
	const bool textChanged = text != m_draft.text();
	if(textChanged)
	{
		m_forceShellEmpty = false;
		m_completionDismissed = false;
		m_browser.reset();
	}
	applyTextWithSpanSync(text, cursor);
	draftEdited();
	if(textChanged)
	{
		emit userEdited();
	}
}

void ComposerModel::moveCursor(int cursor)
{
	if(cursor == m_draft.cursor())
	{
		return;
	}
	m_spanCoalescing = false;
	m_draft.setCursor(cursor);
	updateCompletion();
	emit draftChanged();
}

void ComposerModel::draftEdited()
{
	m_attachments.setAttachments(m_draft.attachments());
	updateCompletion();
	emitCommandSpansIfChanged();
	emit draftChanged();
}

void ComposerModel::changeDraft()
{
	draftEdited();
	emit draftReplaced();
}
void ComposerModel::cancelFileSearch()
{
	m_fileTimer.stop();
	++m_fileSerial;
	m_fileQuery.reset();
	m_pendingGoalFileQuery.clear();
	m_goalFileEarlier.clear();
	m_fileSearchForGoal = false;
	m_files.setPaths({});
}

void ComposerModel::cancelDirSearch()
{
	m_dirTimer.stop();
	++m_dirSerial;
	m_dirKey.reset();
}

void ComposerModel::cancelBinarySearch()
{
	m_binTimer.stop();
	++m_binSerial;
	m_binQuery.reset();
}

void ComposerModel::cancelShellArgSearch()
{
	m_shellArgTimer.stop();
	++m_shellArgSerial;
	m_shellArgPendingPrefix.reset();
	m_shellArgPathFallback = false;
}

void ComposerModel::triggerCompletion()
{
	m_completionDismissed = false;
	if(m_draft.shellMode())
	{
		m_forceShellEmpty = true;
	}
	updateCompletion();
}

void ComposerModel::updateCompletion()
{
	using Kind = compose::CompletionTarget::Kind;
	const compose::CompletionTarget target = compose::completionTarget(m_draft.text(), m_draft.cursor(), m_draft.shellMode(), m_forceShellEmpty);
	m_target = target;
	if(m_completionDismissed || target.kind == Kind::None)
	{
		cancelDirSearch();
		cancelBinarySearch();
		cancelShellArgSearch();
		emit completionChanged();
		cancelFileSearch();
		m_completions.setEntries({});
		return;
	}

	if(target.kind != Kind::ShellArg)
	{
		cancelShellArgSearch();
	}
	const bool isPathKind = target.kind == Kind::ShellPath
	                        || (target.kind == Kind::ShellArg && m_shellArgPathFallback)
	                        || (target.kind == Kind::CommandArg && (target.command == u"cd"_s || target.command == u"export"_s));
	if(!isPathKind)
	{
		cancelDirSearch();
	}
	if(target.kind != Kind::ShellCommand)
	{
		cancelBinarySearch();
	}

	switch(target.kind)
	{
	case Kind::None:
		break;
	case Kind::Command:
		emit completionChanged();
		cancelFileSearch();
		m_completions.setEntries({});
		return;
	case Kind::File:
		emit completionChanged();
		m_completions.setEntries({});
		if(m_fileSearchForGoal || m_fileQuery != target.query)
		{
			m_fileSearchForGoal = false;
			m_fileQuery = target.query;
			++m_fileSerial;
			m_fileTimer.start();
		}
		return;
	case Kind::CommandArg:
		if(target.command != u"goal"_s)
		{
			cancelFileSearch();
		}
		else
		{
			m_files.setPaths({});
		}
		updateArgCompletion();
		break;
	case Kind::ShellCommand:
		cancelFileSearch();
		updateShellCommandCompletion();
		break;
	case Kind::ShellArg:
		cancelFileSearch();
		updateShellArgCompletion();
		break;
	case Kind::ShellPath:
		cancelFileSearch();
		updatePathCompletion(true, false);
		break;
	}
	emit completionChanged();
}

void ComposerModel::updateArgCompletion()
{
	const QString& cmd = m_target.command;
	const QString query = m_target.query.trimmed();
	if(cmd == u"cd"_s)
	{
		updatePathCompletion(false, false);
		return;
	}
	if(cmd == u"export"_s)
	{
		updatePathCompletion(true, true);
		return;
	}
	if(cmd == u"variant"_s)
	{
		updateVariantArgCompletion(query);
		return;
	}
	if(cmd == u"models"_s)
	{
		updateModelArgCompletion(query);
		return;
	}
	if(cmd == u"agents"_s)
	{
		updateAgentArgCompletion(query);
		return;
	}
	if(cmd == u"sessions"_s || cmd == u"close-session"_s)
	{
		updateSessionArgCompletion(query, cmd == u"close-session"_s);
		return;
	}
	if(cmd == u"goal"_s)
	{
		updateGoalArgCompletion();
		return;
	}
	m_completions.setEntries({});
}

void ComposerModel::updateVariantArgCompletion(const QString& query)
{
	QList<CompletionEntry> prefixHits;
	QList<CompletionEntry> subHits;
	const proto::ModelInfo* model = modelInfo();
	const QStringList rawVariants = model ? model->variants : QStringList();
	const QString cur = variant();
	const QString defaultLabel = tr("default");
	if(query.isEmpty() || u"default"_s.startsWith(query, Qt::CaseInsensitive) || defaultLabel.startsWith(query, Qt::CaseInsensitive))
	{
		prefixHits.append({.value = u"default"_s,
		                   .label = defaultLabel,
		                   .detail = cur.isEmpty() ? tr("active") : QString(),
		                   .icon = u"variant"_s,
		                   .mono = true});
	}
	for(const QString& v : rawVariants)
	{
		const CompletionEntry entry{.value = v,
		                            .label = v,
		                            .detail = cur == v ? tr("active") : QString(),
		                            .icon = u"variant"_s,
		                            .mono = true};
		if(v.startsWith(query, Qt::CaseInsensitive))
		{
			prefixHits.append(entry);
		}
		else if(v.contains(query, Qt::CaseInsensitive))
		{
			subHits.append(entry);
		}
	}
	m_completions.setEntries(prefixHits + subHits);
}

void ComposerModel::updateModelArgCompletion(const QString& query)
{
	QList<CompletionEntry> prefixHits;
	QList<CompletionEntry> subHits;
	const qsizetype hash = query.lastIndexOf(u'#');
	const QString modelFilter = hash >= 0 ? query.left(hash) : query;
	const std::optional<QString> variantFilter = hash >= 0 ? std::optional<QString>(query.mid(hash + 1)) : std::nullopt;
	const proto::ModelRef& curRef = m_controller.info().model;

	for(const proto::ModelInfo& m : m_config.config().models)
	{
		const QString fullId = m.provider + u"/"_s + m.id;
		const bool isPrefix = fullId.startsWith(modelFilter, Qt::CaseInsensitive)
		                      || m.id.startsWith(modelFilter, Qt::CaseInsensitive)
		                      || m.name.startsWith(modelFilter, Qt::CaseInsensitive);
		const bool isSub = isPrefix
		                   || fullId.contains(modelFilter, Qt::CaseInsensitive)
		                   || m.name.contains(modelFilter, Qt::CaseInsensitive)
		                   || m.providerName.contains(modelFilter, Qt::CaseInsensitive);
		if(!isSub)
		{
			continue;
		}
		const QString detailBase = m.providerName + (m.name.isEmpty() || m.name == m.id ? QString() : u" · "_s + m.name);
		if(!variantFilter)
		{
			const bool active = curRef.provider == m.provider && curRef.model == m.id;
			(isPrefix ? prefixHits : subHits)
				.append({.value = fullId,
				         .label = fullId,
				         .detail = active ? detailBase + u" · "_s + tr("active") : detailBase,
				         .icon = u"model"_s,
				         .mono = true});
			continue;
		}
		for(const QString& v : m.variants)
		{
			const bool varPrefix = v.startsWith(*variantFilter, Qt::CaseInsensitive);
			if(!varPrefix && !v.contains(*variantFilter, Qt::CaseInsensitive))
			{
				continue;
			}
			const QString spec = fullId + u"#"_s + v;
			(varPrefix ? prefixHits : subHits)
				.append({.value = spec, .label = spec, .detail = detailBase, .icon = u"model"_s, .mono = true});
		}
	}
	m_completions.setEntries(prefixHits + subHits);
}

void ComposerModel::updateAgentArgCompletion(const QString& query)
{
	QList<CompletionEntry> prefixHits;
	QList<CompletionEntry> subHits;
	const QString cur = agentName();
	for(const proto::AgentInfo& a : m_config.config().agents)
	{
		const QString localized = localizedBuiltinAgentDescription(a.name, a.description);
		const bool isPrefix = a.name.startsWith(query, Qt::CaseInsensitive);
		const bool isSub = isPrefix
		                   || a.name.contains(query, Qt::CaseInsensitive)
		                   || localized.contains(query, Qt::CaseInsensitive)
		                   || a.description.contains(query, Qt::CaseInsensitive);
		if(!isSub)
		{
			continue;
		}
		QString detail = localized;
		if(a.name == cur)
		{
			detail = detail.isEmpty() ? tr("active") : detail + u" · "_s + tr("active");
		}
		(isPrefix ? prefixHits : subHits)
			.append({.value = a.name, .label = a.name, .detail = detail, .icon = u"agent"_s, .mono = true});
	}
	m_completions.setEntries(prefixHits + subHits);
}

void ComposerModel::updateGoalArgCompletion()
{
	const QStringList earlier = goalPrefixTokensBefore(m_draft.text(), m_target.start);
	const QString query = unquoteGoalPrefix(m_target.query);
	const auto appendFiltered = [&query](const QList<CompletionEntry>& candidates, QList<CompletionEntry>& prefixHits, QList<CompletionEntry>& subHits) {
		for(const CompletionEntry& entry : candidates)
		{
			if(query.isEmpty() || entry.label.startsWith(query, Qt::CaseInsensitive))
			{
				prefixHits.append(entry);
			}
			else if(entry.label.contains(query, Qt::CaseInsensitive))
			{
				subHits.append(entry);
			}
		}
	};

	if(earlier.isEmpty())
	{
		cancelFileSearch();
		struct SubEntry
		{
			CompletionEntry item;
			QStringList aliases{};
		};
		const QList<SubEntry> subs{
			{{.value = u"show"_s, .label = u"show"_s, .detail = tr("Show current goal"), .trailingSpace = false}},
			{{.value = u"text"_s, .label = u"text"_s, .detail = tr("Set goal text"), .trailingSpace = true}},
			{{.value = u"add"_s, .label = u"add"_s, .detail = tr("Append goal files"), .trailingSpace = true}},
			{{.value = u"files"_s, .label = u"files"_s, .detail = tr("Replace all goal files"), .trailingSpace = true}},
			{{.value = u"remove"_s, .label = u"remove"_s, .detail = tr("Remove goal files"), .trailingSpace = true}, {u"rm"_s}},
			{{.value = u"clear"_s, .label = u"clear"_s, .detail = tr("Clear goal, text, or files"), .trailingSpace = true}},
		};
		QList<CompletionEntry> prefixHits;
		QList<CompletionEntry> subHits;
		for(const SubEntry& sub : subs)
		{
			if(query.isEmpty() || sub.item.label.startsWith(query, Qt::CaseInsensitive)
			   || std::ranges::any_of(sub.aliases, [&query](const QString& alias) { return alias.startsWith(query, Qt::CaseInsensitive); }))
			{
				prefixHits.append(sub.item);
			}
			else if(sub.item.label.contains(query, Qt::CaseInsensitive)
			        || std::ranges::any_of(sub.aliases, [&query](const QString& alias) { return alias.contains(query, Qt::CaseInsensitive); }))
			{
				subHits.append(sub.item);
			}
		}
		prefixHits.append(subHits);
		m_completions.setEntries(std::move(prefixHits));
		return;
	}

	const QString sub = earlier.first().toLower();
	if(sub == u"add"_s || sub == u"files"_s)
	{
		if(!m_fileSearchForGoal || m_fileQuery != query || m_goalFileEarlier != earlier)
		{
			m_fileSearchForGoal = true;
			m_fileQuery = query;
			m_pendingGoalFileQuery = query;
			m_goalFileEarlier = earlier;
			++m_fileSerial;
			m_fileTimer.start();
		}
		return;
	}
	cancelFileSearch();
	if(sub == u"remove"_s || sub == u"rm"_s)
	{
		QSet<QString> picked;
		for(qsizetype i = 1; i < earlier.size(); ++i)
		{
			picked.insert(earlier.at(i));
		}
		const QStringList bound = m_controller.info().goal ? m_controller.info().goal->files : QStringList{};
		QList<CompletionEntry> candidates;
		for(const QString& path : bound)
		{
			if(!picked.contains(path))
				candidates.append({.value = quoteGoalPath(path, false), .label = path, .trailingSpace = true});
		}
		QList<CompletionEntry> prefixHits;
		QList<CompletionEntry> subHits;
		appendFiltered(candidates, prefixHits, subHits);
		prefixHits.append(subHits);
		m_completions.setEntries(std::move(prefixHits));
		return;
	}
	if(sub == u"clear"_s && earlier.size() == 1)
	{
		const QList<CompletionEntry> scopes{
			{.value = u"text"_s, .label = u"text"_s, .detail = tr("Clear goal text only"), .trailingSpace = false},
			{.value = u"files"_s, .label = u"files"_s, .detail = tr("Clear goal files only"), .trailingSpace = false},
		};
		QList<CompletionEntry> prefixHits;
		QList<CompletionEntry> subHits;
		appendFiltered(scopes, prefixHits, subHits);
		prefixHits.append(subHits);
		m_completions.setEntries(std::move(prefixHits));
		return;
	}
	m_completions.setEntries({});
}

void ComposerModel::updateSessionArgCompletion(const QString& query, bool closeMode)
{
	if(!m_directory)
	{
		m_completions.setEntries({});
		return;
	}
	QSet<QString> alreadyPicked;
	if(closeMode)
	{
		const QString& fullText = m_draft.text();
		qsizetype spaceIdx = 0;
		while(spaceIdx < fullText.size() && fullText[spaceIdx].isSpace())
		{
			++spaceIdx;
		}
		while(spaceIdx < fullText.size() && !fullText[spaceIdx].isSpace())
		{
			++spaceIdx;
		}
		const QString earlier = fullText.mid(spaceIdx, m_target.start - spaceIdx);
		for(const QString& tok : earlier.split(u' ', Qt::SkipEmptyParts))
		{
			alreadyPicked.insert(tok.toLower());
		}
	}

	const QList<proto::SessionInfo> list = closeMode ? m_directory->liveSessions() : m_directory->allSessions();
	QHash<QString, int> nameCounts;
	for(const proto::SessionInfo& s : list)
	{
		if(!s.name.isEmpty())
		{
			++nameCounts[s.name.toLower()];
		}
	}

	QList<CompletionEntry> prefixHits;
	QList<CompletionEntry> subHits;
	for(const proto::SessionInfo& s : list)
	{
		const int sameNameCount = s.name.isEmpty() ? 0 : nameCounts.value(s.name.toLower());
		const bool uniqueName = sameNameCount == 1;
		const bool pickedById = alreadyPicked.contains(s.id.toLower());
		const bool pickedByName = uniqueName && alreadyPicked.contains(s.name.toLower());
		if(closeMode && (pickedById || pickedByName))
		{
			continue;
		}
		const QString baseLabel = !s.name.isEmpty() ? s.name : s.id;
		const QString label = sameNameCount > 1 ? u"%1 (%2)"_s.arg(s.name, s.id) : baseLabel;
		const bool isPrefix = baseLabel.startsWith(query, Qt::CaseInsensitive) || s.id.startsWith(query, Qt::CaseInsensitive);
		const bool isSub = isPrefix
		                   || baseLabel.contains(query, Qt::CaseInsensitive)
		                   || s.id.contains(query, Qt::CaseInsensitive)
		                   || s.title.contains(query, Qt::CaseInsensitive)
		                   || refgui::workspace::oneLine(s.title).contains(query, Qt::CaseInsensitive);
		if(!isSub)
		{
			continue;
		}
		QString detail = sessionDetail(s);
		if(!closeMode)
		{
			const QString stateTag = s.live ? tr("live") : tr("history");
			detail = detail.isEmpty() ? stateTag : detail + u" · "_s + stateTag;
		}
		(isPrefix ? prefixHits : subHits)
			.append({.value = sessionTokenValue(s, uniqueName),
			         .label = label,
			         .detail = detail,
			         .icon = u"chat"_s,
			         .mono = true,
			         .trailingSpace = closeMode});
	}
	m_completions.setEntries(prefixHits + subHits);
}

void ComposerModel::updatePathCompletion(bool includeFiles, bool isExport)
{
	const SplitPath split = splitPathQuery(m_target.query);
	const QString& cwd = m_controller.info().cwd;

	if(m_dirCache.valid
	   && m_dirCache.cwd == cwd
	   && m_dirCache.dir == split.dirToRequest
	   && (m_dirCache.includeFiles == includeFiles || (!includeFiles && m_dirCache.includeFiles)))
	{
		cancelDirSearch();
		m_completions.setEntries(buildPathEntries(split.typedPrefix, split.leafPrefix, m_dirCache.dirs, m_dirCache.files, includeFiles, isExport, split.separator));
		return;
	}

	if(isExport)
	{
		m_completions.setEntries(buildPathEntries(split.typedPrefix, split.leafPrefix, {}, {}, includeFiles, true, split.separator));
	}
	else if(!m_dirCache.valid || m_dirCache.dir != split.dirToRequest)
	{
		m_completions.setEntries({});
	}

	const QString key = cwd + u'\0' + split.dirToRequest + u'\0' + (includeFiles ? u"1"_s : u"0"_s);
	if(m_dirKey != key)
	{
		m_dirKey = key;
		m_pendingDir = split.dirToRequest;
		m_pendingIncludeFiles = includeFiles;
		++m_dirSerial;
		m_dirTimer.setInterval(split.leafPrefix.isEmpty() ? std::chrono::milliseconds{0} : DirSearchDelay);
		m_dirTimer.start();
	}
}

QList<CompletionEntry> ComposerModel::buildPathEntries(const QString& typedPrefix,
                                                       const QString& leafPrefix,
                                                       const QStringList& dirs,
                                                       const QStringList& files,
                                                       bool includeFiles,
                                                       bool isExport,
                                                       QChar separator) const
{
	QList<CompletionEntry> result;
	QString defaultExportName;
	if(isExport && !m_controller.sessionId().isEmpty())
	{
		defaultExportName = u"ref-session-"_s + m_controller.sessionId() + u".md"_s;
		if(defaultExportName.startsWith(leafPrefix, Qt::CaseInsensitive))
		{
			result.append({.value = typedPrefix + defaultExportName,
			               .label = defaultExportName,
			               .prefixLabel = typedPrefix,
			               .detail = tr("default"),
			               .icon = u"file-text"_s,
			               .isDirectory = false,
			               .mono = true,
			               .trailingSpace = false});
		}
	}

	for(const QString& dir : dirs)
	{
		if(!dir.startsWith(leafPrefix, Qt::CaseInsensitive))
		{
			continue;
		}
		// Skip dotfiles unless the user explicitly started typing `.`.
		if(dir.startsWith(u'.') && !leafPrefix.startsWith(u'.'))
		{
			continue;
		}
		result.append({.value = typedPrefix + dir + separator,
		               .prefixLabel = typedPrefix,
		               .detail = {},
		               .icon = u"folder"_s,
		               .isDirectory = true,
		               .mono = true,
		               .trailingSpace = false});
	}

	if(includeFiles)
	{
		const bool addTrailingSpace = m_target.kind == compose::CompletionTarget::Kind::ShellPath
		                              || m_target.kind == compose::CompletionTarget::Kind::ShellArg;
		for(const QString& file : files)
		{
			if(!file.startsWith(leafPrefix, Qt::CaseInsensitive))
			{
				continue;
			}
			if(file.startsWith(u'.') && !leafPrefix.startsWith(u'.'))
			{
				continue;
			}
			if(isExport && file == defaultExportName)
			{
				continue;
			}
			result.append({.value = typedPrefix + file,
			               .label = file,
			               .prefixLabel = typedPrefix,
			               .detail = {},
			               .icon = u"file"_s,
			               .isDirectory = false,
			               .mono = true,
			               .trailingSpace = addTrailingSpace});
		}
	}

	return result;
}

void ComposerModel::updateShellCommandCompletion()
{
	const QString& query = m_target.query;
	if(m_binCache.valid && m_binCache.query == query)
	{
		cancelBinarySearch();
		m_completions.setEntries(buildShellCommandEntries(query, m_binCache.binaries));
		return;
	}

	QStringList interimBinaries;
	if(m_binCache.valid && !m_binCache.query.isEmpty() && query.startsWith(m_binCache.query, Qt::CaseInsensitive))
	{
		for(const QString& bin : m_binCache.binaries)
		{
			if(bin.contains(query, Qt::CaseInsensitive))
			{
				interimBinaries.append(bin);
			}
		}
	}
	m_completions.setEntries(buildShellCommandEntries(query, interimBinaries));

	if(m_binQuery != query)
	{
		m_binQuery = query;
		++m_binSerial;
		m_binTimer.setInterval(m_forceShellEmpty ? std::chrono::milliseconds{0} : BinarySearchDelay);
		m_binTimer.start();
	}
}

QList<CompletionEntry> ComposerModel::buildShellCommandEntries(const QString& query, const QStringList& binaries) const
{
	QList<CompletionEntry> result;
	QSet<QString> seenHistory;
	if(m_target.atLineStart)
	{
		QList<CompletionEntry> historyPrefix;
		QList<CompletionEntry> historySub;
		const QStringList& allHistory = m_history.items();
		for(qsizetype idx = allHistory.size() - 1; idx >= 0; --idx)
		{
			const QString& raw = allHistory.at(idx);
			if(!raw.startsWith(ShellPrefix))
			{
				continue;
			}
			const QString cmdLine = raw.mid(ShellPrefix.size()).trimmed();
			if(cmdLine.isEmpty() || seenHistory.contains(cmdLine))
			{
				continue;
			}
			seenHistory.insert(cmdLine);
			const CompletionEntry entry{.value = cmdLine,
			                            .label = cmdLine,
			                            .detail = tr("history"),
			                            .icon = u"history"_s,
			                            .mono = true,
			                            .trailingSpace = false};
			if(query.isEmpty() || cmdLine.startsWith(query, Qt::CaseInsensitive))
			{
				historyPrefix.append(entry);
			}
			else if(cmdLine.contains(query, Qt::CaseInsensitive))
			{
				historySub.append(entry);
			}
		}
		result = historyPrefix + historySub;
		if(result.size() > MaxShellHistoryMatches)
		{
			result.resize(MaxShellHistoryMatches);
		}
	}

	for(const QString& bin : binaries)
	{
		if(seenHistory.contains(bin))
		{
			continue;
		}
		result.append({.value = bin,
		               .label = bin,
		               .detail = {},
		               .icon = u"terminal"_s,
		               .mono = true,
		               .trailingSpace = true});
	}
	return result;
}

void ComposerModel::updateShellArgCompletion()
{
	const QString& fullText = m_draft.text();
	const qsizetype cursor = m_draft.cursor();
	const qsizetype lineStart = cursor > 0 ? fullText.lastIndexOf(u'\n', cursor - 1) + 1 : 0;
	const QString beforeCursorLine = fullText.mid(lineStart, cursor - lineStart);
	const int cursorInLine = static_cast<int>(beforeCursorLine.toUtf8().size());
	const QString& cwd = m_controller.info().cwd;
	if(m_shellArgCache.valid && m_shellArgCache.cwd == cwd && m_shellArgCache.linePrefix == beforeCursorLine)
	{
		m_shellArgTimer.stop();
		++m_shellArgSerial;
		m_shellArgPendingPrefix.reset();
		if(!m_shellArgCache.items.isEmpty())
		{
			m_shellArgPathFallback = false;
			cancelDirSearch();
			m_completions.setEntries(buildShellArgEntries(m_shellArgCache.items));
			return;
		}
		if(m_target.query.startsWith(u'-'))
		{
			m_shellArgPathFallback = false;
			cancelDirSearch();
			m_completions.setEntries({});
			return;
		}
		m_shellArgPathFallback = true;
		updatePathCompletion(true, false);
		return;
	}

	const QStringView tail = m_shellArgCache.valid && beforeCursorLine.startsWith(m_shellArgCache.linePrefix)
	                             ? QStringView(beforeCursorLine).mid(m_shellArgCache.linePrefix.size())
	                             : QStringView{};
	const bool sameTokenPrefix = m_shellArgCache.valid
	                             && m_shellArgCache.cwd == cwd
	                             && beforeCursorLine.startsWith(m_shellArgCache.linePrefix)
	                             && !std::ranges::any_of(tail, [](QChar c) { return c.isSpace(); });

	if(sameTokenPrefix)
	{
		if(!m_shellArgCache.items.isEmpty())
		{
			m_shellArgPathFallback = false;
			cancelDirSearch();
			QList<proto::ShellCompletionItem> prefixHits;
			QList<proto::ShellCompletionItem> subHits;
			for(const proto::ShellCompletionItem& item : m_shellArgCache.items)
			{
				if(item.value.startsWith(m_target.query, Qt::CaseInsensitive))
				{
					prefixHits.append(item);
				}
				else if(item.value.contains(m_target.query, Qt::CaseInsensitive))
				{
					subHits.append(item);
				}
			}
			m_completions.setEntries(buildShellArgEntries(prefixHits + subHits));
		}
		else if(m_target.query.startsWith(u'-'))
		{
			m_shellArgPathFallback = false;
			cancelDirSearch();
			m_completions.setEntries({});
		}
		else if(m_shellArgPathFallback)
		{
			updatePathCompletion(true, false);
		}
	}
	else
	{
		m_shellArgPathFallback = false;
		cancelDirSearch();
		m_completions.setEntries({});
	}

	if(m_shellArgPendingPrefix != beforeCursorLine || (m_forceShellEmpty && m_shellArgTimer.isActive()))
	{
		m_shellArgPendingPrefix = beforeCursorLine;
		m_shellArgPendingCursor = cursorInLine;
		m_shellArgPendingQuery = m_target.query;
		++m_shellArgSerial;
		m_shellArgTimer.setInterval(m_forceShellEmpty ? std::chrono::milliseconds{0} : ShellArgSearchDelay);
		m_shellArgTimer.start();
	}
}

QList<CompletionEntry> ComposerModel::buildShellArgEntries(const QList<proto::ShellCompletionItem>& items) const
{
	QList<CompletionEntry> result;
	result.reserve(items.size());
	for(const proto::ShellCompletionItem& item : items)
	{
		result.append({.value = item.value,
		               .label = item.value,
		               .detail = item.description,
		               .icon = u"terminal"_s,
		               .mono = true,
		               .trailingSpace = shellArgTrailingSpace(item.value)});
	}
	return result;
}

QCoro::Task<> ComposerModel::findFiles(QString query, quint64 serial)
{
	const QPointer<ComposerModel> self(this); // the model can be gone when the answer arrives
	const auto result = co_await m_controller.listFiles(std::move(query), FileLimit);
	if(!self || serial != m_fileSerial)
	{
		co_return;
	}
	if(!result)
	{
		// No toast: this runs while typing. The list of the previous query would be wrong now.
		if(!client::isConnectionLost(result.error()))
		{
			qCWarning(lcComposer) << "file search failed:" << result.error();
		}
		m_files.setPaths({});
		co_return;
	}
	m_files.setPaths(*result);
}

QCoro::Task<> ComposerModel::findGoalFiles(QString query, quint64 serial)
{
	const QPointer<ComposerModel> self(this);
	const auto result = co_await m_controller.listFiles(std::move(query), FileLimit);
	if(!self || serial != m_fileSerial)
	{
		co_return;
	}
	if(!result)
	{
		if(!client::isConnectionLost(result.error()))
		{
			qCWarning(lcComposer) << "goal file search failed:" << result.error();
		}
		m_completions.setEntries({});
		co_return;
	}
	const QStringList earlier = goalPrefixTokensBefore(m_draft.text(), m_target.start);
	QSet<QString> picked;
	for(qsizetype i = 1; i < earlier.size(); ++i)
	{
		picked.insert(earlier.at(i));
	}
	QList<CompletionEntry> entries;
	entries.reserve(result->size());
	for(const QString& path : *result)
	{
		if(picked.contains(path))
		{
			continue;
		}
		const bool isDir = path.endsWith(u'/');
		entries.append({.value = quoteGoalPath(path, isDir), .label = path, .isDirectory = isDir, .trailingSpace = !isDir});
	}
	m_completions.setEntries(std::move(entries));
}

QCoro::Task<> ComposerModel::findDirs(QString cwd, QString dir, bool includeFiles, quint64 serial)
{
	const QPointer<ComposerModel> self(this);
	const auto result = co_await m_controller.listDirs(dir, includeFiles);
	if(!self || serial != m_dirSerial)
	{
		co_return;
	}
	m_dirKey.reset();
	const bool isExport = m_target.kind == compose::CompletionTarget::Kind::CommandArg && m_target.command == u"export"_s;
	const SplitPath split = splitPathQuery(m_target.query);
	if(!result)
	{
		m_dirCache = {};
		m_completions.setEntries(isExport ? buildPathEntries(split.typedPrefix, split.leafPrefix, {}, {}, includeFiles, true, split.separator) : QList<CompletionEntry>{});
		co_return;
	}
	m_dirCache = {.cwd = std::move(cwd),
	              .dir = std::move(dir),
	              .includeFiles = includeFiles,
	              .dirs = result->dirs,
	              .files = result->files,
	              .valid = true};
	if(split.dirToRequest == m_dirCache.dir)
	{
		m_completions.setEntries(buildPathEntries(split.typedPrefix, split.leafPrefix, m_dirCache.dirs, m_dirCache.files, includeFiles, isExport, split.separator));
	}
}

QCoro::Task<> ComposerModel::findBinaries(QString query, quint64 serial)
{
	const QPointer<ComposerModel> self(this);
	const auto result = co_await m_controller.listBinaries(query, BinaryLimit);
	if(!self || serial != m_binSerial)
	{
		co_return;
	}
	m_binQuery.reset();
	if(!result)
	{
		co_return;
	}
	m_binCache = {.query = query, .binaries = *result, .valid = true};
	if(m_target.kind == compose::CompletionTarget::Kind::ShellCommand && m_target.query == query)
	{
		m_completions.setEntries(buildShellCommandEntries(query, m_binCache.binaries));
	}
}

QCoro::Task<> ComposerModel::findShellArg(QString linePrefix, int cursorInLine, QString query, quint64 serial)
{
	const QPointer<ComposerModel> self(this);
	const QString cwd = m_controller.info().cwd;
	const auto result = co_await m_controller.completeShell(linePrefix, cursorInLine, ShellArgLimit);
	if(!self || serial != m_shellArgSerial)
	{
		co_return;
	}
	m_shellArgPendingPrefix.reset();
	if(!result)
	{
		if(!client::isConnectionLost(result.error()))
		{
			qCWarning(lcComposer) << "shell arg completion failed:" << result.error();
		}
		m_shellArgCache = {};
		m_shellArgPathFallback = false;
		m_completions.setEntries({});
		emit completionChanged();
		co_return;
	}
	m_shellArgCache = {.cwd = cwd, .linePrefix = std::move(linePrefix), .items = *result, .valid = true};
	if(m_target.kind != compose::CompletionTarget::Kind::ShellArg)
	{
		co_return;
	}
	if(!result->isEmpty())
	{
		m_shellArgPathFallback = false;
		cancelDirSearch();
		m_completions.setEntries(buildShellArgEntries(*result));
		emit completionChanged();
		co_return;
	}
	if(query.startsWith(u'-'))
	{
		m_shellArgPathFallback = false;
		cancelDirSearch();
		m_completions.setEntries({});
		emit completionChanged();
		co_return;
	}
	m_shellArgPathFallback = true;
	updatePathCompletion(true, false);
	emit completionChanged();
}

void ComposerModel::syncShellMode(bool wasShellMode)
{
	if(m_draft.shellMode() == wasShellMode)
	{
		return;
	}
	if(!m_draft.shellMode())
	{
		m_forceShellEmpty = false;
	}
	emit shellModeChanged();
}

void ComposerModel::leaveShell()
{
	if(!m_draft.shellMode())
	{
		return;
	}
	pushSpanUndo(m_commandSpans);
	m_commandSpans.clear();
	m_draft.clear();
	syncShellMode(true);
	changeDraft();
}

bool ComposerModel::submit()
{
	if(m_draft.isEmpty())
	{
		return false;
	}
	if(m_commandSpans.isEmpty() && !m_draft.shellMode() && m_draft.attachments().isEmpty()
	   && workspace::CommandRegistry::isSingleSlashToken(m_draft.text()))
	{
		const QString typed = m_draft.text().trimmed().mid(1);
		if(!isCustomCommandName(typed))
		{
			const QString suggestion = workspace::CommandRegistry::suggestSlashFrom(typed, m_config.config().commands);
			const QString message = suggestion.isEmpty()
				? tr("Unknown command /%1").arg(typed)
				: tr("Unknown command /%1 — did you mean /%2?").arg(typed, suggestion);
			emit toastRequested(workspace::ToastLevel::Warn, message);
			return false;
		}
	}
	if(!isReady())
	{
		emit failed(tr("Not connected to the ref backend."));
		return false;
	}
	m_forceShellEmpty = false;
	m_browser.reset();
	disarmInterrupt();

	const bool wasShell = m_draft.shellMode();
	if(wasShell)
	{
		const QString command = m_draft.text().trimmed();
		m_history.push(ShellPrefix + command);
		m_draft.take();
		clearSpanHistory();
		syncShellMode(wasShell);
		changeDraft();
		sendShell(command);
		return true;
	}

	if(!m_commandSpans.isEmpty())
	{
		const QString originalText = m_draft.text();
		const QList<CommandSpan> originalSpans = m_commandSpans;
		QList<proto::NamedImage> images;
		for(const auto& attachment : m_draft.attachments())
		{
			images.append(attachment.image);
		}
		const bool isLeadingSingle = originalSpans.size() == 1 && QStringView(originalText).left(originalSpans.first().start).trimmed().isEmpty();
		m_history.push(isLeadingSingle ? originalText.trimmed() : originalText);
		m_draft.take();
		clearSpanHistory();
		syncShellMode(wasShell);
		changeDraft();
		expandSpansAndSend(originalText, originalSpans, std::move(images));
		return true;
	}

	m_history.push(m_draft.text());
	QList<proto::NamedImage> images;
	for(const auto& attachment : m_draft.attachments())
	{
		images.append(attachment.image);
	}
	const QString text = m_draft.take().text.trimmed();
	clearSpanHistory();
	syncShellMode(wasShell);
	changeDraft();
	sendPrompt(text, std::move(images), true);
	return true;
}

void ComposerModel::finishCommand()
{
	const bool wasShell = m_draft.shellMode();
	m_forceShellEmpty = false;
	m_browser.reset();
	m_history.push(m_draft.text());
	m_draft.take();
	clearSpanHistory();
	syncShellMode(wasShell);
	changeDraft();
}
void ComposerModel::runCustomCommand(const QString& name, const QString& args)
{
	if(!isReady())
	{
		emit failed(tr("Not connected to the ref backend."));
		return;
	}
	expandAndSend(name, args);
}

template<typename T>
QCoro::Task<bool> ComposerModel::awaitAndReport(QCoro::Task<client::Result<T>> request, std::function<void()> onFailure)
{
	const QPointer<ComposerModel> self(this); // the model can be gone when the answer arrives
	const auto result = co_await std::move(request);
	if(!self)
	{
		co_return false;
	}
	if(result)
	{
		co_return true;
	}
	if(onFailure)
	{
		onFailure();
	}
	emit failed(result.error());
	co_return false;
}

QCoro::Task<> ComposerModel::sendPrompt(QString text, QList<proto::NamedImage> images, bool restoreOnFailure)
{
	const auto restore = [&] {
		if(restoreOnFailure)
		{
			restoreDraft(text, images);
		}
	};
	if(co_await awaitAndReport(m_controller.send(text, imageData(images)), restore))
	{
		emit sent();
	}
}

QCoro::Task<> ComposerModel::sendShell(QString command)
{
	// Back into the box as a shell line, so nothing typed is lost.
	const auto restore = [&] {
		restoreDraftWithMode(command, {}, true);
	};
	if(co_await awaitAndReport(m_controller.runShell(command), restore))
	{
		emit sent();
	}
}

QCoro::Task<> ComposerModel::expandAndSend(QString name, QString args)
{
	const QPointer<ComposerModel> self(this); // the model can be gone when the answer arrives
	const auto expanded = co_await m_controller.expandCommand(std::move(name), std::move(args));
	if(!self)
	{
		co_return;
	}
	if(!expanded)
	{
		emit failed(expanded.error());
		co_return;
	}
	if(expanded->trimmed().isEmpty())
	{
		emit toastRequested(workspace::ToastLevel::Warn, tr("The command expanded to nothing"));
		co_return;
	}
	co_await sendPrompt(*expanded, {}, false);
}

QCoro::Task<> ComposerModel::expandSpansAndSend(QString originalText, QList<CommandSpan> originalSpans, QList<proto::NamedImage> images)
{
	const QPointer<ComposerModel> self(this);
	const bool isLeadingSingle = originalSpans.size() == 1 && QStringView(originalText).left(originalSpans.first().start).trimmed().isEmpty();
	QString finalText;
	if(isLeadingSingle)
	{
		const CommandSpan& span = originalSpans.first();
		const QString args = originalText.mid(span.end).trimmed();
		const auto expanded = co_await m_controller.expandCommand(span.name, args);
		if(!self)
		{
			co_return;
		}
		if(!expanded)
		{
			restoreDraftWithSpans(originalText, images, originalSpans);
			emit failed(expanded.error());
			co_return;
		}
		if(expanded->trimmed().isEmpty())
		{
			emit toastRequested(workspace::ToastLevel::Warn, tr("The command expanded to nothing"));
			co_return;
		}
		finalText = *expanded;
	}
	else
	{
		QString assembled;
		qsizetype pos = 0;
		for(const CommandSpan& span : originalSpans)
		{
			const auto expanded = co_await m_controller.expandCommand(span.name, QString());
			if(!self)
			{
				co_return;
			}
			if(!expanded)
			{
				restoreDraftWithSpans(originalText, images, originalSpans);
				emit failed(expanded.error());
				co_return;
			}
			assembled += QStringView(originalText).mid(pos, span.start - pos);
			assembled += *expanded;
			pos = span.end;
		}
		assembled += QStringView(originalText).mid(pos);
		finalText = assembled.trimmed();
		if(finalText.isEmpty() && images.isEmpty())
		{
			emit toastRequested(workspace::ToastLevel::Warn, tr("The command expanded to nothing"));
			co_return;
		}
	}

	const auto restore = [&] {
		restoreDraftWithSpans(originalText, images, originalSpans);
	};
	if(co_await awaitAndReport(m_controller.send(finalText, imageData(images)), restore))
	{
		emit sent();
	}
}
bool ComposerModel::historyPrevious()
{
	const bool shell = m_draft.shellMode();
	const bool atStart = m_draft.text().isEmpty() || m_draft.cursor() == 0 || (shell && !m_draft.text().contains(u'\n'));
	if(!m_browser.browsing() && !atStart)
	{
		return false;
	}
	const QString current = shell ? ShellPrefix + m_draft.text() : m_draft.text();
	if(const auto entry = m_browser.previous(current, shell))
	{
		fillFromHistory(*entry);
	}
	return m_browser.browsing();
}

bool ComposerModel::historyNext()
{
	const bool onLastLine = m_draft.text().indexOf(u'\n', m_draft.cursor()) < 0;
	if(!m_browser.browsing() || !onLastLine)
	{
		return false;
	}
	const auto entry = m_browser.next();
	if(!entry)
	{
		return false;
	}
	fillFromHistory(*entry);
	return true;
}

void ComposerModel::fillFromHistory(const QString& entry)
{
	const bool wasShell = m_draft.shellMode();
	const bool isShell = entry.startsWith(ShellPrefix);
	const QString text = isShell ? entry.mid(ShellPrefix.size()) : entry;
	if(text != m_draft.text() || isShell != wasShell)
	{
		pushSpanUndo(m_commandSpans);
		m_commandSpans.clear();
	}
	else
	{
		m_spanCoalescing = false;
	}
	m_forceShellEmpty = false;
	m_draft.replace(text, text.size(), isShell);
	syncShellMode(wasShell);
	m_completionDismissed = isShell; // avoid popping binary completions while walking shell history
	changeDraft();
}

void ComposerModel::withdraw(int row)
{
	const QString id = m_queue.idAt(row);
	if(id.isEmpty())
	{
		return;
	}
	m_queue.setRemoving(id, true);
	removeQueued(id);
}

QCoro::Task<> ComposerModel::removeQueued(QString messageId)
{
	const QPointer<ComposerModel> self(this); // the model can be gone when the answer arrives
	const auto result = co_await m_controller.removeQueued(messageId);
	if(!self)
	{
		co_return;
	}
	m_queue.setRemoving(messageId, false);
	if(!result)
	{
		emit failed(result.error());
		co_return;
	}
	if(!result->removed)
	{
		emit toastRequested(workspace::ToastLevel::Info, tr("Already sent; the prompt can no longer be removed"));
		co_return;
	}
	restoreDraft(result->text, result->images);
}

void ComposerModel::restoreDraft(const QString& text, const QList<proto::NamedImage>& images)
{
	restoreDraftWithMode(text, images, false);
}

void ComposerModel::restoreDraftWithMode(const QString& text, const QList<proto::NamedImage>& images, bool shellMode)
{
	restoreDraftWithSpans(text, images, {}, shellMode);
}

void ComposerModel::restoreDraftWithSpans(const QString& text,
                                          const QList<proto::NamedImage>& images,
                                          const QList<CommandSpan>& spans,
                                          bool shellMode)
{
	if(text.trimmed().isEmpty() && images.isEmpty())
	{
		return;
	}
	const bool wasShell = m_draft.shellMode();
	const QString prevText = m_draft.text();
	qsizetype keepEnd = prevText.size();
	while(keepEnd > 0 && prevText[keepEnd - 1].isSpace())
	{
		--keepEnd;
	}
	const QList<CommandSpan> prevSpans = m_commandSpans;
	pushSpanUndo(prevSpans);
	m_forceShellEmpty = false;
	m_draft.restore(text, images, shellMode);
	const qsizetype prefixOffset = keepEnd == 0 ? 0 : keepEnd + 2;
	QList<CommandSpan> merged;
	if(keepEnd > 0)
	{
		for(const CommandSpan& span : prevSpans)
		{
			if(span.end <= keepEnd)
			{
				merged.append(span);
			}
		}
	}
	if(!spans.isEmpty())
	{
		const QStringView restoredTail = QStringView(m_draft.text()).mid(prefixOffset);
		const QList<CommandSpan> adjusted = adjustRestoredSpansForImageRenumber(text, restoredTail, spans);
		for(const CommandSpan& span : adjusted)
		{
			merged.append({.start = span.start + prefixOffset, .end = span.end + prefixOffset, .name = span.name});
		}
	}
	m_commandSpans = normalizeCommandSpans(m_draft.text(), std::move(merged));
	syncShellMode(wasShell);
	m_browser.reset();
	changeDraft();
}

void ComposerModel::clearDraft()
{
	const bool wasShell = m_draft.shellMode();
	if(m_draft.text().size() >= DiscardKeepLength)
	{
		m_history.push(wasShell ? ShellPrefix + m_draft.text() : m_draft.text());
	}
	if(!m_draft.text().isEmpty() || !m_draft.attachments().isEmpty() || wasShell)
	{
		pushSpanUndo(m_commandSpans);
	}
	else
	{
		m_spanCoalescing = false;
	}
	m_commandSpans.clear();
	m_forceShellEmpty = false;
	m_draft.clear();
	syncShellMode(wasShell);
	m_browser.reset();
	changeDraft();
}

bool ComposerModel::escape()
{
	if(hasVisibleCompletion())
	{
		dismissCompletion();
		return true;
	}
	if(m_draft.shellMode())
	{
		pushSpanUndo(m_commandSpans);
		m_draft.setShellMode(false);
		syncShellMode(true);
		updateCompletion();
		emit draftChanged();
		return true;
	}
	if(!m_controller.isTurnInProgress())
	{
		return false;
	}
	if(m_interruptTimer.isActive())
	{
		disarmInterrupt();
		emit interruptRequested();
		return true;
	}
	m_interruptTimer.start();
	emit interruptArmedChanged();
	return true;
}

void ComposerModel::disarmInterrupt()
{
	if(!m_interruptTimer.isActive())
	{
		return;
	}
	m_interruptTimer.stop();
	emit interruptArmedChanged();
}

void ComposerModel::dismissCompletion()
{
	if(m_completionDismissed && !m_forceShellEmpty)
	{
		return;
	}
	m_forceShellEmpty = false;
	m_completionDismissed = true;
	updateCompletion();
}

void ComposerModel::acceptFile(int row)
{
	const QString path = m_files.pathAt(row);
	if(path.isEmpty() || m_target.kind != compose::CompletionTarget::Kind::File)
	{
		return;
	}
	const QString& text = m_draft.text();
	const QString mention = u"@"_s + path + u" "_s;
	qsizetype restStart = m_draft.cursor();
	if(text.mid(restStart).startsWith(u' '))
	{
		++restStart; // the space after the mention is already there
	}
	applyTextWithSpanSync(text.left(m_target.start) + mention + text.mid(restStart), m_target.start + mention.size(), {}, m_target.start, restStart);
	changeDraft();
}

bool ComposerModel::isStandaloneCommandTarget() const
{
	if(m_target.kind != compose::CompletionTarget::Kind::Command)
	{
		return false;
	}
	const QString& text = m_draft.text();
	return QStringView(text).left(m_target.start).trimmed().isEmpty()
	       && QStringView(text).mid(m_target.end).trimmed().isEmpty();
}

void ComposerModel::completeCommand(const QString& name, bool appendSpace, bool isCustom)
{
	const bool custom = isCustom || isCustomCommandName(name);
	const QString token = u"/"_s + name;
	const QString replacement = token + (appendSpace ? u" "_s : QString());
	if(m_target.kind == compose::CompletionTarget::Kind::Command)
	{
		const QString& current = m_draft.text();
		qsizetype restStart = m_target.end;
		if(replacement.endsWith(u' ') && current.mid(restStart).startsWith(u' '))
		{
			++restStart;
		}
		std::optional<CommandSpan> added;
		if(custom)
		{
			added = CommandSpan{.start = m_target.start, .end = m_target.start + token.size(), .name = name};
		}
		applyTextWithSpanSync(current.left(m_target.start) + replacement + current.mid(restStart),
		                      m_target.start + replacement.size(),
		                      added,
		                      m_target.start,
		                      restStart);
	}
	else
	{
		std::optional<CommandSpan> added;
		if(custom)
		{
			added = CommandSpan{.start = 0, .end = token.size(), .name = name};
		}
		applyTextWithSpanSync(replacement, replacement.size(), added, 0, m_draft.text().size());
	}
	m_completionDismissed = true;
	changeDraft();
}

bool ComposerModel::acceptCompletionItem(int row, bool viaEnter)
{
	const CompletionEntry* found = m_completions.entryAt(row);
	if(!found)
	{
		return false;
	}
	const CompletionEntry entry = *found;
	const compose::CompletionTarget target = m_target;
	const bool isCloseSession = target.kind == compose::CompletionTarget::Kind::CommandArg && target.command == u"close-session"_s;
	const bool isGoal = target.kind == compose::CompletionTarget::Kind::CommandArg && target.command == u"goal"_s;
	const QStringList goalEarlier = isGoal ? goalPrefixTokensBefore(m_draft.text(), target.start) : QStringList{};
	const QString goalSub = goalEarlier.isEmpty() ? QString() : goalEarlier.first().toLower();
	const bool isGoalSubWithArgs = isGoal && goalEarlier.isEmpty() && entry.value != u"show"_s;
	const bool isGoalMultiPath = isGoal && (goalSub == u"add"_s || goalSub == u"files"_s || goalSub == u"remove"_s || goalSub == u"rm"_s);
	const bool isMultiArg = isCloseSession || isGoalMultiPath;

	QString replacement = entry.value;
	const bool addSpace = !entry.isDirectory && entry.trailingSpace && !(isMultiArg && viaEnter);
	if(addSpace && !replacement.endsWith(u' '))
	{
		replacement += u' ';
	}

	const QString& current = m_draft.text();
	qsizetype restStart = target.end;
	if(addSpace && current.mid(restStart).startsWith(u' '))
	{
		++restStart;
	}

	const bool shouldSubmit = viaEnter && !entry.isDirectory && target.kind == compose::CompletionTarget::Kind::CommandArg && !isGoalSubWithArgs;
	const bool keepOpen = entry.isDirectory
	                      || (target.kind == compose::CompletionTarget::Kind::ShellCommand && addSpace)
	                      || (target.kind == compose::CompletionTarget::Kind::ShellArg && !addSpace)
	                      || (isMultiArg && !viaEnter)
	                      || (isGoalSubWithArgs && entry.value != u"text"_s);
	m_forceShellEmpty = false;
	m_completionDismissed = !keepOpen;
	applyTextWithSpanSync(current.left(target.start) + replacement + current.mid(restStart),
	                      target.start + replacement.size(),
	                      {},
	                      target.start,
	                      restStart);
	changeDraft();
	return shouldSubmit;
}

bool ComposerModel::pasteFromClipboard()
{
	if(m_draft.shellMode())
	{
		return false;
	}
	const QMimeData* data = QGuiApplication::clipboard()->mimeData();
	if(!data)
	{
		return false;
	}
	if(data->hasUrls() && attachImageUrls(data->urls(), false) > 0)
	{
		return true;
	}
	if(data->hasText())
	{
		const auto file = compose::imageFromPath(data->text());
		if(!file)
		{
			emit failed(file.error());
			return true;
		}
		if(!*file)
		{
			return false; // plain text
		}
		attachImage(**file);
		return true;
	}
	if(!data->hasImage())
	{
		return false;
	}
	const QImage image = qvariant_cast<QImage>(data->imageData());
	QByteArray bytes;
	QBuffer buffer(&bytes);
	if(image.isNull() || !image.save(&buffer, "PNG"))
	{
		return false;
	}
	if(bytes.size() > compose::MaxImageBytes)
	{
		emit failed(tr("The image is larger than %1 MiB.").arg(compose::MaxImageMiB));
		return true;
	}
	attachImage(compose::imageFromBytes(bytes, PngMime, PastedImageName));
	return true;
}

bool ComposerModel::canPaste() const
{
	const QMimeData* data = QGuiApplication::clipboard()->mimeData();
	if(!data)
	{
		return false;
	}
	return data->hasImage() || data->hasUrls() || data->hasText();
}

int ComposerModel::attachUrls(const QList<QUrl>& urls)
{
	return attachImageUrls(urls, true);
}

int ComposerModel::attachImageUrls(const QList<QUrl>& urls, bool reportOthers)
{
	int handled = 0;
	bool pathInserted = false;
	for(const QUrl& url : urls)
	{
		const auto file = compose::imageFromUrl(url);
		if(!file)
		{
			emit failed(file.error());
			continue;
		}
		if(*file)
		{
			attachImage(**file);
			++handled;
			continue;
		}
		if(url.isLocalFile())
		{
			const QString localPath = url.toLocalFile();
			if(QFileInfo::exists(localPath))
			{
				const QString prevText = m_draft.text();
				pushSpanUndo(m_commandSpans);
				m_draft.insertPath(localPath);
				m_commandSpans = syncCommandSpans(prevText, m_draft.text(), m_commandSpans, m_draft.cursor());
				pathInserted = true;
				++handled;
				continue;
			}
			if(reportOthers)
			{
				emit toastRequested(workspace::ToastLevel::Warn, tr("File not found: %1").arg(localPath));
			}
			continue;
		}
		if(reportOthers)
		{
			emit toastRequested(workspace::ToastLevel::Warn, tr("%1 is not a local file").arg(url.toDisplayString()));
		}
	}
	if(pathInserted)
	{
		changeDraft();
	}
	return handled;
}

void ComposerModel::attachImage(proto::NamedImage image)
{
	const QString prevText = m_draft.text();
	pushSpanUndo(m_commandSpans);
	m_draft.attach(std::move(image));
	m_commandSpans = syncCommandSpans(prevText, m_draft.text(), m_commandSpans, m_draft.cursor());
	changeDraft();
}

void ComposerModel::removeAttachment(int row)
{
	if(row < 0 || row >= m_draft.attachments().size())
	{
		return;
	}
	const QString prevText = m_draft.text();
	pushSpanUndo(m_commandSpans);
	m_draft.removeAttachment(row);
	m_commandSpans = syncCommandSpans(prevText, m_draft.text(), m_commandSpans);
	changeDraft();
}

int ComposerModel::snapCursor(int cursor, int previousCursor) const
{
	const qsizetype imageSnapped = m_draft.snapCursor(cursor, previousCursor);
	if(imageSnapped != cursor)
	{
		return static_cast<int>(imageSnapped);
	}
	const qsizetype clamped = std::clamp<qsizetype>(cursor, 0, m_draft.text().size());
	for(const CommandSpan& span : m_commandSpans)
	{
		if(clamped > span.start && clamped < span.end)
		{
			if(previousCursor <= span.start)
			{
				return static_cast<int>(span.end);
			}
			if(previousCursor >= span.end)
			{
				return static_cast<int>(span.start);
			}
			return static_cast<int>((clamped - span.start) < (span.end - clamped) ? span.start : span.end);
		}
	}
	return static_cast<int>(clamped);
}

QVariantMap ComposerModel::expandSelection(int start, int end) const
{
	const qsizetype rawLo = std::clamp<qsizetype>(std::min(start, end), 0, m_draft.text().size());
	const qsizetype rawHi = std::clamp<qsizetype>(std::max(start, end), 0, m_draft.text().size());
	if(rawLo == rawHi)
	{
		return {{u"start"_s, static_cast<int>(rawLo)}, {u"end"_s, static_cast<int>(rawHi)}, {u"changed"_s, false}};
	}
	qsizetype lo = rawLo;
	qsizetype hi = rawHi;
	bool progressed = true;
	while(progressed)
	{
		progressed = false;
		const auto [imgLo, imgHi] = m_draft.expandSelection(lo, hi);
		if(imgLo != lo || imgHi != hi)
		{
			lo = imgLo;
			hi = imgHi;
			progressed = true;
		}
		for(const CommandSpan& span : m_commandSpans)
		{
			if(lo < span.end && hi > span.start)
			{
				const qsizetype nextLo = std::min(lo, span.start);
				const qsizetype nextHi = std::max(hi, span.end);
				if(nextLo != lo || nextHi != hi)
				{
					lo = nextLo;
					hi = nextHi;
					progressed = true;
				}
			}
		}
	}
	return {{u"start"_s, static_cast<int>(lo)},
	        {u"end"_s, static_cast<int>(hi)},
	        {u"changed"_s, lo != rawLo || hi != rawHi}};
}

bool ComposerModel::deletePlaceholderAt(int cursor, bool backward)
{
	const QString prevText = m_draft.text();
	const QList<CommandSpan> prevSpans = m_commandSpans;
	if(m_draft.deletePlaceholderAt(cursor, backward))
	{
		pushSpanUndo(prevSpans);
		m_commandSpans = syncCommandSpans(prevText, m_draft.text(), prevSpans, m_draft.cursor());
		m_forceShellEmpty = false;
		m_completionDismissed = false;
		m_browser.reset();
		changeDraft();
		emit userEdited();
		return true;
	}
	const qsizetype clamped = std::clamp<qsizetype>(cursor, 0, prevText.size());
	for(const CommandSpan& span : prevSpans)
	{
		const bool hitBackward = backward && (clamped == span.end || (clamped > span.start && clamped < span.end));
		const bool hitForward = !backward && (clamped == span.start || (clamped > span.start && clamped < span.end));
		if(!hitBackward && !hitForward)
		{
			continue;
		}
		qsizetype delStart = span.start;
		qsizetype delEnd = span.end;
		if(delEnd < prevText.size() && prevText[delEnd] == u' ')
		{
			++delEnd;
		}
		else if(delStart > 0 && prevText[delStart - 1] == u' ')
		{
			--delStart;
		}
		const QString nextText = prevText.left(delStart) + prevText.mid(delEnd);
		pushSpanUndo(prevSpans);
		m_draft.replace(nextText, delStart, m_draft.shellMode());
		m_commandSpans = normalizeCommandSpans(m_draft.text(), shiftSpansForRangeEdit(prevSpans, delStart, delEnd, 0));
		m_forceShellEmpty = false;
		m_completionDismissed = false;
		m_browser.reset();
		changeDraft();
		emit userEdited();
		return true;
	}
	return false;
}

bool ComposerModel::undo()
{
	const bool wasShell = m_draft.shellMode();
	if(!m_draft.undo())
	{
		return false;
	}
	m_spanCoalescing = false;
	if(!m_spanUndo.isEmpty())
	{
		m_spanRedo.append(m_commandSpans);
		m_commandSpans = normalizeCommandSpans(m_draft.text(), m_spanUndo.takeLast());
	}
	m_forceShellEmpty = false;
	m_completionDismissed = false;
	m_browser.reset();
	syncShellMode(wasShell);
	changeDraft();
	emit userEdited();
	return true;
}

bool ComposerModel::redo()
{
	const bool wasShell = m_draft.shellMode();
	if(!m_draft.redo())
	{
		return false;
	}
	m_spanCoalescing = false;
	if(!m_spanRedo.isEmpty())
	{
		m_spanUndo.append(m_commandSpans);
		m_commandSpans = normalizeCommandSpans(m_draft.text(), m_spanRedo.takeLast());
	}
	m_forceShellEmpty = false;
	m_completionDismissed = false;
	m_browser.reset();
	syncShellMode(wasShell);
	changeDraft();
	emit userEdited();
	return true;
}

} // namespace refgui::composer
