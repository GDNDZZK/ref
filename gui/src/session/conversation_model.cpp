// Adapted from an early version of LightBlueCube/qutie
#include "session/conversation_model.h"
#include "session/fence_splitter.h"
#include "session/markdown_importer.h"
#include "session/preview_image.h"

#include <QCoreApplication>

#include <QDateTime>
#include <QJsonDocument>
#include <QStringTokenizer>
#include <algorithm>
#include <limits>
#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::session
{
namespace
{

using SourceKind = proto::MessageSource::Kind;

bool isSessionSource(std::optional<SourceKind> kind)
{
	return kind == SourceKind::Peer || kind == SourceKind::Spawn;
}

bool isFoldableUser(const Block& block)
{
	return block.kind == Block::Kind::User
	       && (block.sourceKind == SourceKind::Compaction || isSessionSource(block.sourceKind)
	           || block.sourceKind == SourceKind::Instructions);
}

bool isRichSessionTool(const Block& block)
{
	return block.kind == Block::Kind::Tool
	       && (block.toolName == u"send_message"_s || block.toolName == u"create_session"_s || block.toolName == u"resume_session"_s);
}

bool hasRichBlocks(const Block& block)
{
	return (isFoldableUser(block) && block.sourceKind != SourceKind::Instructions) || isRichSessionTool(block);
}

QString extractRichToolText(const QString& inputJson)
{
	if(inputJson.isEmpty())
	{
		return {};
	}
	const QJsonDocument doc = QJsonDocument::fromJson(inputJson.toUtf8());
	if(!doc.isObject())
	{
		return {};
	}
	const QJsonObject obj = doc.object();
	for(const QLatin1StringView key : {"message"_L1, "prompt"_L1})
	{
		const QJsonValue val = obj.value(key);
		if(val.isString())
		{
			const QString text = val.toString();
			if(!text.isEmpty())
			{
				return text;
			}
		}
	}
	return {};
}

bool partMatchesToolTarget(const proto::ToolPart& tool, QStringView kind, QStringView needle)
{
	if(needle.isEmpty())
	{
		return false;
	}
	const QString needleStr = needle.toString();
	if(kind == u"peer_msg")
	{
		if(tool.name != u"send_message"_s && tool.name != u"resume_session"_s)
		{
			return false;
		}
		const QJsonObject meta = tool.meta.toObject();
		if(meta.value(u"message_id"_s).toString() == needleStr)
		{
			return true;
		}
		return tool.output && tool.output->contains(needleStr);
	}
	if(kind == u"spawn_child")
	{
		if(tool.name != u"create_session"_s)
		{
			return false;
		}
		const QJsonObject meta = tool.meta.toObject();
		if(meta.value(u"session_id"_s).toString() == needleStr)
		{
			return true;
		}
		return tool.output && tool.output->contains(needleStr);
	}
	return false;
}

bool opensTurn(const Block& block)
{
	// User messages from these start a new turn; the others are interjections.
	return block.kind == Block::Kind::User && isTurnSourceKind(block.sourceKind);
}

bool isCompactionMessage(const proto::Message& message)
{
	return message.role == proto::Role::User && message.source.kind == proto::MessageSource::Kind::Compaction;
}

std::optional<quint64> maxSeq(std::optional<quint64> a, std::optional<quint64> b)
{
	if(!a)
	{
		return b;
	}
	if(!b)
	{
		return a;
	}
	return std::max(*a, *b);
}

QList<int> changedRoles(const Block& before, const Block& after)
{
	using Role = ConversationModel::Role;
	const std::pair<Role, bool> differences[] = {
		{Role::KindRole, before.kind != after.kind},
		{Role::ContentRole, before.content != after.content},
		{Role::LanguageRole, before.language != after.language},
		{Role::TableHeadersRole, before.tableHeaders != after.tableHeaders},
		{Role::TableAlignmentsRole, before.tableAlignments != after.tableAlignments},
		{Role::TableRowsRole, before.tableRows != after.tableRows},
		{Role::RichBlocksRole, (hasRichBlocks(before) || hasRichBlocks(after))
			&& (before.kind != after.kind || before.sourceKind != after.sourceKind || before.content != after.content
			    || before.toolName != after.toolName || before.inputJson != after.inputJson)},
		{Role::StreamingRole, before.streaming != after.streaming},
		{Role::OutputRole, before.output != after.output},
		{Role::FailedRole, before.failed != after.failed},
		{Role::MessageIdRole, before.messageId != after.messageId},
		{Role::PartIndexRole, before.partIndex != after.partIndex},
		{Role::SourceRole, before.sourceKind != after.sourceKind},
		{Role::SenderRole, before.sender != after.sender},
		{Role::SenderIdRole, before.senderId != after.senderId},
		{Role::PeerMessageIdRole, before.peerMessageId != after.peerMessageId},
		{Role::OpensTurnRole, before.kind != after.kind || before.sourceKind != after.sourceKind},
		{Role::TimeRole, before.time != after.time},
		{Role::ToolNameRole, before.toolName != after.toolName},
		{Role::PurposeRole, before.purpose != after.purpose},
		{Role::ToolStateRole, before.toolStateKind != after.toolStateKind},
		{Role::InputJsonRole, before.inputJson != after.inputJson},
		{Role::RawInputRole, before.rawInput != after.rawInput},
		{Role::CallIdRole, before.callId != after.callId},
		{Role::TimeEndRole, before.timeEnd != after.timeEnd},
		{Role::PreviewContextRole, before.previewContext != after.previewContext},
		{Role::RunAtRole, before.runAt != after.runAt},
		{Role::MetaRole, before.meta != after.meta},
		{Role::LiveOutputRole, before.liveOutput != after.liveOutput},
		{Role::WarningsRole, before.warnings != after.warnings},
		{Role::ImagesRole, before.images != after.images},
		{Role::AgentRole, before.agent != after.agent},
		{Role::ModelIdRole, before.modelId != after.modelId},
		{Role::VariantRole, before.variant != after.variant},
		{Role::TokensInRole, before.tokensIn != after.tokensIn},
		{Role::TokensOutRole, before.tokensOut != after.tokensOut},
		{Role::InterruptedRole, before.interrupted != after.interrupted},
		{Role::ErroredRole, before.errored != after.errored},
		{Role::HumanRole, before.human != after.human},
		{Role::ExpandedRole, before.kind != after.kind || before.sourceKind != after.sourceKind
			|| (before.kind == Block::Kind::Reasoning && before.streaming != after.streaming)},
		{Role::SeqRole, before.seq != after.seq},
		{Role::GoalContextTextRole, before.goalContextText != after.goalContextText},
		{Role::GoalImageCountRole, before.goalImageCount != after.goalImageCount},
		{Role::GoalEntriesRole, before.goalContextText != after.goalContextText},
		{Role::InstructionPathsRole, before.instructionPaths != after.instructionPaths},
		{Role::InstructionEntriesRole, (before.sourceKind == SourceKind::Instructions || after.sourceKind == SourceKind::Instructions)
			&& (before.sourceKind != after.sourceKind || before.content != after.content)},
		{Role::FenceClosedRole, before.fenceClosed != after.fenceClosed},
	};
	QList<int> roles;
	for(const auto& [role, differs] : differences)
	{
		if(differs)
		{
			roles.append(role);
		}
	}
	return roles;
}

QVariantMap previewToVariant(const proto::EditPreview& preview)
{
	return {{u"diff"_s, preview.diff}, {u"added"_s, preview.added}, {u"removed"_s, preview.removed}, {u"truncated"_s, preview.truncated}};
}

QVariantList imagesToVariant(const QList<Block::ImageRef>& images)
{
	QVariantList list;
	for(const Block::ImageRef& image : images)
	{
		list.append(QVariantMap{{u"id"_s, image.id}, {u"mime"_s, image.mime}, {u"size"_s, image.size}, {u"name"_s, image.name}});
	}
	return list;
}

// What a delta for a part not seen yet creates, same as the terminal client does.
proto::Part newPartFor(proto::Delta::Kind kind, qsizetype index)
{
	const qint64 now = QDateTime::currentMSecsSinceEpoch();
	switch(kind)
	{
	case proto::Delta::Kind::Text:
		return proto::TextPart{.text = {}, .time = now};
	case proto::Delta::Kind::Reasoning:
		return proto::ReasoningPart{.text = {}, .time = now};
	case proto::Delta::Kind::ToolInput:
		return proto::ToolPart{.callId = u"pending-%1"_s.arg(index), .name = {}, .time = now};
	}
	Q_UNREACHABLE_RETURN(proto::TextPart{});
}

QList<proto::Part> partsOf(const auto& nodes)
{
	QList<proto::Part> parts;
	for(const auto& node : nodes)
	{
		parts.append(node.part);
	}
	return parts;
}

// Match only the outer envelope emitted by the server's summary_text. Keep the
// original line endings and never interpret an older summary inside this one.
QString compactionDisplayText(const QString& raw)
{
	constexpr QStringView Header = u"[Context compacted. Summary of the conversation so far:]";
	constexpr QStringView Todo = u"[Todo list at compaction time (may be stale or inaccurate; prefer the summary above):]";
	constexpr QStringView Footer = u"[Continue from here.]";
	const auto leadingGap = [](QStringView text) -> qsizetype {
		if(text.startsWith(u"\r\n\r\n"))
		{
			return 4;
		}
		return text.startsWith(u"\n\n") ? 2 : 0;
	};
	const auto trailingGap = [](QStringView text) -> qsizetype {
		if(text.endsWith(u"\r\n\r\n"))
		{
			return 4;
		}
		return text.endsWith(u"\n\n") && !text.endsWith(u"\r\n\n") ? 2 : 0;
	};

	if(!raw.startsWith(Header) || !raw.endsWith(Footer))
	{
		return raw;
	}
	const QStringView inner = QStringView(raw).sliced(Header.size()).chopped(Footer.size());
	const qsizetype leading = leadingGap(inner);
	const qsizetype trailing = trailingGap(inner);
	if(!leading || !trailing || inner.size() <= leading + trailing)
	{
		return raw;
	}
	const QStringView body = inner.sliced(leading).chopped(trailing);
	if(body.trimmed().isEmpty())
	{
		return raw;
	}

	// Only the last standalone heading can introduce the snapshot. An identical
	// phrase in an item's description must not obscure that heading.
	qsizetype heading = -1;
	qsizetype itemsStart = -1;
	for(qsizetype pos = body.indexOf(Todo); pos >= 0; pos = body.indexOf(Todo, pos + Todo.size()))
	{
		const qsizetype after = pos + Todo.size();
		const qsizetype gap = leadingGap(body.sliced(after));
		if(gap && (pos == 0 || trailingGap(body.first(pos))))
		{
			heading = pos;
			itemsStart = after + gap;
		}
	}
	if(heading < 0)
	{
		return body.toString();
	}
	const QStringView summary = body.first(heading);
	if(summary.trimmed().isEmpty())
	{
		return raw;
	}

	// A multiline description may have unmarked continuation lines. In that
	// case (or for any unknown task format) keep the heading and the whole list.
	const QStringView items = body.sliced(itemsStart);
	if(items.isEmpty() || items.endsWith(u'\n') || items.endsWith(u'\r'))
	{
		return body.toString();
	}
	for(QStringView line : items.tokenize(QChar(u'\n')))
	{
		if(line.endsWith(u'\r'))
		{
			line.chop(1);
		}
		const bool marked = line.startsWith(u"- [ ] ") || line.startsWith(u"- [~] ")
		                    || line.startsWith(u"- [x] ") || line.startsWith(u"- [-] ");
		if(!marked || line.contains(u'\r') || line.sliced(6).trimmed().isEmpty())
		{
			return body.toString();
		}
	}

	if(summary.contains(u"```") || summary.contains(u"~~~"))
	{
		// Include the gap before the heading so feed sees the last complete line.
		bool inCode = false;
		for(const auto& event : FenceSplitter{}.feed(summary))
		{
			if(std::holds_alternative<FenceSplitter::CodeOpened>(event))
			{
				inCode = true;
			}
			else if(std::holds_alternative<FenceSplitter::CodeClosed>(event))
			{
				inCode = false;
			}
		}
		if(inCode)
		{
			return body.toString();
		}
	}
	QString display = summary.toString();
	display.append(items);
	return display;
}

void ensureRichBlocksCache(const Block& block)
{
	const bool foldableUser = isFoldableUser(block);
	const bool richTool = isRichSessionTool(block);
	if(!foldableUser && !richTool)
	{
		return;
	}
	const QString& cacheSource = richTool ? block.inputJson : block.content;
	const bool valid = block.richBlocksCache.populated && block.richBlocksCache.kind == block.kind
	                   && (richTool ? (block.richBlocksCache.toolName == block.toolName)
	                                : (block.richBlocksCache.sourceKind == block.sourceKind))
	                   && block.richBlocksCache.source == cacheSource;
	if(valid)
	{
		return;
	}
	block.richBlocksCache.populated = true;
	block.richBlocksCache.kind = block.kind;
	block.richBlocksCache.sourceKind = block.sourceKind;
	block.richBlocksCache.toolName = block.toolName;
	block.richBlocksCache.source = cacheSource;
	block.richBlocksCache.segments.clear();

	QString sourceText = richTool
	    ? extractRichToolText(block.inputJson)
	    : (isSessionSource(block.sourceKind) ? stripSessionEnvelope(*block.sourceKind, block.content) : block.content);
	if(block.kind == Block::Kind::User && block.sourceKind == SourceKind::Compaction)
	{
		sourceText = compactionDisplayText(block.content);
	}
	block.richBlocksCache.segments = buildRichSegments(sourceText);
}

} // namespace

int ConversationModel::rowCount(const QModelIndex& parent) const
{
	return parent.isValid() ? 0 : static_cast<int>(m_rows.size()) + (m_tailShown ? 1 : 0);
}

// The tail error is the row after the last of `m_rows`.
const Block& ConversationModel::blockAt(qsizetype row) const
{
	return row < m_rows.size() ? m_rows.at(row) : m_tailBlock;
}

bool ConversationModel::isExpandedByDefault(const Block& block) const
{
	switch(block.kind)
	{
	case Block::Kind::Reasoning:
		return block.streaming || m_reasoningExpanded;
	case Block::Kind::Tool:
		return m_toolsExpanded;
	case Block::Kind::User:
	case Block::Kind::Markdown:
	case Block::Kind::Table:
	case Block::Kind::Code:
	case Block::Kind::Math:
	case Block::Kind::Error:
	case Block::Kind::Image:
	case Block::Kind::Meta:
		return false;
	}
	Q_UNREACHABLE_RETURN(false);
}

bool ConversationModel::isExpanded(const Block& block) const
{
	const bool foldable = isFoldableUser(block) || block.kind == Block::Kind::Reasoning || block.kind == Block::Kind::Tool;
	if(!foldable)
	{
		return false;
	}
	const PartKey key{block.messageId, block.partIndex};
	if(const auto it = m_expandedOverrides.constFind(key); it != m_expandedOverrides.constEnd())
	{
		return it.value();
	}
	return isExpandedByDefault(block);
}

QVariant ConversationModel::data(const QModelIndex& index, int role) const
{
	Q_ASSERT(checkIndex(index, CheckIndexOption::IndexIsValid | CheckIndexOption::ParentIsInvalid));
	const Block& block = blockAt(index.row());

	switch(role)
	{
	case KindRole:
		return kindName(block.kind);
	case ContentRole:
		return block.content;
	case LanguageRole:
		return block.language;
	case TableHeadersRole:
		return block.tableHeaders;
	case TableAlignmentsRole:
		return block.tableAlignments;
	case TableRowsRole: {
		QVariantList rows;
		rows.reserve(block.tableRows.size());
		for(const QStringList& row : block.tableRows)
		{
			rows.append(row);
		}
		return rows;
	}
	case RichBlocksRole:
		if(!hasRichBlocks(block))
		{
			return QVariantList{};
		}
		ensureRichBlocksCache(block);
		return block.richBlocksCache.segments;
	case StreamingRole:
		return block.streaming;
	case OutputRole:
		return block.output;
	case FailedRole:
		return block.failed;
	case MessageIdRole:
		return block.messageId;
	case PartIndexRole:
		return static_cast<int>(block.partIndex);
	case SourceRole:
		return sourceName(block.sourceKind);
	case SenderRole:
		return block.sender;
	case SenderIdRole:
		return block.senderId;
	case PeerMessageIdRole:
		return block.peerMessageId;
	case OpensTurnRole:
		return index.row() > 0 && opensTurn(block);
	case TimeRole:
		return block.time;
	case ToolNameRole:
		return block.toolName;
	case PurposeRole:
		return block.purpose;
	case ToolStateRole:
		return toolStateName(block.toolStateKind);
	case InputJsonRole:
		return block.inputJson;
	case RawInputRole:
		return block.rawInput;
	case CallIdRole:
		return block.callId;
	case TimeEndRole:
		return block.timeEnd;
	case PreviewContextRole:
		return m_pacing.contains({block.messageId, block.partIndex}) ? QVariantMap{} : block.previewContext;
	case RunAtRole:
		return block.runAt;
	case MetaRole:
		return block.meta.toVariantMap();
	case LiveOutputRole:
		return block.liveOutput;
	case WarningsRole:
		return block.warnings;
	case PermissionPreviewRole:
		if(block.kind == Block::Kind::Tool && block.toolStateKind == proto::ToolState::AwaitingPermission && m_permissionPreviews.contains(block.callId))
		{
			return previewToVariant(m_permissionPreviews.value(block.callId));
		}
		return QVariantMap();
	case ImagesRole:
		return imagesToVariant(block.images);
	case AgentRole:
		return block.agent;
	case ModelIdRole:
		return block.modelId;
	case VariantRole:
		return block.variant;
	case TokensInRole:
		return block.tokensIn;
	case TokensOutRole:
		return block.tokensOut;
	case InterruptedRole:
		return block.interrupted;
	case ErroredRole:
		return block.errored;
	case HumanRole:
		return block.human;
	case StaleRole:
		return block.stale;
	case ContextStartRole:
		return block.contextStart;
	case ExpandedRole:
		return isExpanded(block);
	case ShowAllRole:
		return m_shownAll.contains({block.messageId, block.partIndex});
	case SeqRole:
		return static_cast<qulonglong>(block.seq);
	case TightAfterRole:
		return index.row() + 1 < m_rows.size() && m_rows.at(index.row() + 1).kind == Block::Kind::Meta;
	case FollowedByReasoningRole:
		return index.row() + 1 < m_rows.size() && m_rows.at(index.row() + 1).kind == Block::Kind::Reasoning;
	case GoalContextTextRole:
		return block.goalContextText;
	case GoalImageCountRole:
		return block.goalImageCount;
	case GoalEntriesRole:
		return block.goalContextText.isEmpty() ? QVariantList{} : parseGoalSections(block.goalContextText);
	case InstructionPathsRole:
		return block.instructionPaths;
	case InstructionEntriesRole:
		return block.sourceKind == SourceKind::Instructions ? parseInstructionSections(block.content) : QVariantList{};
	case FenceClosedRole:
		return block.fenceClosed;
	default:
		return {};
	}
}

ConversationModel::ConversationModel(QObject* parent)
	: QAbstractListModel(parent)
{
	// Tool states change through row updates of any kind; the summary follows all of them.
	connect(this, &QAbstractItemModel::dataChanged, this, [this](const QModelIndex& topLeft, const QModelIndex& bottomRight, const QList<int>& roles) {
		if(roles.isEmpty() || roles.contains(ToolStateRole) || roles.contains(CallIdRole))
		{
			refreshToolSummary();
		}
		if(!roles.contains(TightAfterRole) && !roles.contains(FollowedByReasoningRole) && (roles.isEmpty() || roles.contains(KindRole)))
		{
			const int from = std::max(0, topLeft.row() - 1);
			const int to = std::min(static_cast<int>(m_rows.size()) - 1, bottomRight.row() - 1);
			if(from <= to)
			{
				emit dataChanged(index(from), index(to), {TightAfterRole, FollowedByReasoningRole});
			}
		}
	});
	connect(this, &QAbstractItemModel::rowsInserted, this, [this](const QModelIndex&, int first, int) {
		refreshToolSummary();
		if(first > 0 && first - 1 < rowCount())
		{
			const QModelIndex changed = index(first - 1);
			emit dataChanged(changed, changed, {TightAfterRole, FollowedByReasoningRole});
		}
	});
	connect(this, &QAbstractItemModel::rowsRemoved, this, [this](const QModelIndex&, int first, int) {
		refreshToolSummary();
		if(first > 0 && first - 1 < rowCount())
		{
			const QModelIndex changed = index(first - 1);
			emit dataChanged(changed, changed, {TightAfterRole, FollowedByReasoningRole});
		}
	});
	connect(this, &QAbstractItemModel::modelReset, this, &ConversationModel::refreshToolSummary);
}

void ConversationModel::refreshToolSummary()
{
	ToolSummary summary;
	bool lastToolSeen = false;
	for(qsizetype i = m_rows.size() - 1; i >= 0; --i)
	{
		const Block& block = m_rows.at(i);
		if(block.kind != Block::Kind::Tool)
		{
			continue;
		}
		if(!lastToolSeen)
		{
			summary.lastToolDelayed = block.toolStateKind == proto::ToolState::Delayed;
			if(summary.lastToolDelayed)
			{
				summary.lastDelayedCallId = block.callId;
			}
			lastToolSeen = true;
		}
		if(block.toolStateKind == proto::ToolState::AwaitingPermission)
		{
			++summary.awaitingPermission;
			summary.oldestAwaitingCallId = block.callId; // the loop runs backwards: the last one set is the oldest
		}
	}
	if(summary == m_toolSummary)
	{
		return;
	}
	m_toolSummary = summary;
	emit toolSummaryChanged();
}

QHash<int, QByteArray> ConversationModel::roleNames() const
{
	return {
		{KindRole, "kind"},
		{ContentRole, "content"},
		{LanguageRole, "language"},
		{TableHeadersRole, "tableHeaders"},
		{TableAlignmentsRole, "tableAlignments"},
		{TableRowsRole, "tableRows"},
		{RichBlocksRole, "richBlocks"},
		{StreamingRole, "streaming"},
		{OutputRole, "output"},
		{FailedRole, "failed"},
		{MessageIdRole, "messageId"},
		{PartIndexRole, "partIndex"},
		{SourceRole, "source"},
		{SenderRole, "sender"},
		{SenderIdRole, "senderId"},
		{PeerMessageIdRole, "peerMessageId"},
		{OpensTurnRole, "opensTurn"},
		{TimeRole, "time"},
		{ToolNameRole, "toolName"},
		{PurposeRole, "purpose"},
		{ToolStateRole, "toolState"},
		{InputJsonRole, "inputJson"},
		{RawInputRole, "rawInput"},
		{CallIdRole, "callId"},
		{TimeEndRole, "timeEnd"},
		{PreviewContextRole, "previewContext"},
		{RunAtRole, "runAt"},
		{MetaRole, "meta"},
		{LiveOutputRole, "liveOutput"},
		{WarningsRole, "warnings"},
		{PermissionPreviewRole, "permissionPreview"},
		{ImagesRole, "images"},
		{AgentRole, "agent"},
		{ModelIdRole, "modelId"},
		{VariantRole, "variant"},
		{TokensInRole, "tokensIn"},
		{TokensOutRole, "tokensOut"},
		{InterruptedRole, "interrupted"},
		{ErroredRole, "errored"},
		{HumanRole, "human"},
		{StaleRole, "stale"},
		{ContextStartRole, "contextStart"},
		{ExpandedRole, "expanded"},
		{ShowAllRole, "showAll"},
		{SeqRole, "seq"},
		{TightAfterRole, "tightAfter"},
		{FollowedByReasoningRole, "followedByReasoning"},
		{GoalContextTextRole, "goalContextText"},
		{GoalImageCountRole, "goalImageCount"},
		{GoalEntriesRole, "goalEntries"},
		{InstructionPathsRole, "instructionPaths"},
		{InstructionEntriesRole, "instructionEntries"},
		{FenceClosedRole, "fenceClosed"},
	};
}

ConversationModel::Built ConversationModel::buildNodes(const QList<proto::Message>& messages, quint64 startSeq)
{
	Built built;
	built.nodes.reserve(messages.size());
	for(qsizetype i = 0; i < messages.size(); ++i)
	{
		MessageNode node = makeNode(messages.at(i));
		QList<Block> rows = buildRows(node);
		const quint64 seq = startSeq + static_cast<quint64>(i);
		for(Block& b : rows)
		{
			b.seq = seq;
		}
		built.rows += rows;
		built.nodes.append(std::move(node));
	}
	return built;
}

namespace
{

using PreviewRows = QHash<QString, const Block*>;

QString previewKey(const Block& row)
{
	return previewPart(row.messageId, row.partIndex) + u':' + row.previewContext.value(u"segment"_s).toString();
}

void inheritPreview(Block& row, PreviewRows& previous)
{
	if(row.previewContext.isEmpty())
	{
		return;
	}
	const auto it = previous.find(previewKey(row));
	if(it == previous.end())
	{
		return;
	}
	const Block& old = *it.value();
	if(old.kind == row.kind && old.content == row.content && old.previewContext == row.previewContext)
	{
		row.previewContext = old.previewContext;
		row.previewImages = old.previewImages;
		previous.erase(it);
	}
}

} // namespace

// Undo and jumps replace history without going through removeMessage or either trim path.
ConversationModel::DiscardedImages ConversationModel::reconcileImages(QList<Block>& rows) const
{
	QSet<QString> removed;
	PreviewRows previews;
	for(const Block& row : std::as_const(m_rows))
	{
		removed.insert(row.messageId);
		if(!row.previewContext.isEmpty())
		{
			previews.insert(previewKey(row), &row);
		}
	}
	for(Block& row : rows)
	{
		removed.remove(row.messageId);
		inheritPreview(row, previews);
	}
	QSet<QString> parts;
	for(const Block* old : std::as_const(previews))
	{
		if(!removed.contains(old->messageId) && !m_pacing.contains({old->messageId, old->partIndex}))
		{
			parts.insert(previewPart(old->messageId, old->partIndex));
		}
	}
	return {removed.values(), parts.values()};
}

void ConversationModel::invalidateImages(const DiscardedImages& discarded)
{
	if(!discarded.messages.isEmpty())
	{
		emit messagesEvicted(discarded.messages);
	}
	if(!discarded.parts.isEmpty())
	{
		emit previewPartsEvicted(discarded.parts);
	}
	if(!discarded.messages.isEmpty() || !discarded.parts.isEmpty())
	{
		emit previewImagesChanged();
	}
}

void ConversationModel::reset(const QList<proto::Message>& messages,
                              quint64 totalMessages,
                              quint64 startSeq,
                              std::optional<quint64> lastCompactionSeq)
{
	auto [nodes, rows] = buildNodes(messages, startSeq);
	const auto removed = reconcileImages(rows);
	m_pacing.clear();
	const quint64 nextTotal = std::max<quint64>(totalMessages, startSeq + static_cast<quint64>(messages.size()));

	beginResetModel();
	m_loadedStart = startSeq;
	m_totalMessages = nextTotal;
	m_messages = std::move(nodes);
	m_rows = std::move(rows);
	m_permissionPreviews.clear();
	m_lastCompactionSeq = maxSeq(lastCompactionSeq, scanLastCompactionSeq());
	endResetModel();
	refreshDerivedState();
	invalidateImages(removed);
	emit windowChanged();
}

void ConversationModel::replaceHistory(const QList<proto::Message>& messages,
                                       quint64 totalMessages,
                                       quint64 startSeq,
                                       std::optional<quint64> lastCompactionSeq)
{
	auto [nodes, rows] = buildNodes(messages, startSeq);
	const auto removed = reconcileImages(rows);
	m_pacing.clear();
	const quint64 nextTotal = std::max<quint64>(totalMessages, startSeq + static_cast<quint64>(messages.size()));

	const qsizetype comparable = std::min(m_rows.size(), rows.size());
	qsizetype kept = 0;
	while(kept < comparable && changedRoles(m_rows.at(kept), rows.at(kept)).isEmpty())
	{
		++kept;
	}

	if(kept < m_rows.size())
	{
		beginRemoveRows({}, static_cast<int>(kept), static_cast<int>(m_rows.size()) - 1);
		m_loadedStart = startSeq;
		m_totalMessages = nextTotal;
		m_messages = nodes;
		m_rows.remove(kept, m_rows.size() - kept);
		endRemoveRows();
	}
	else
	{
		m_loadedStart = startSeq;
		m_totalMessages = nextTotal;
		m_messages = nodes;
	}

	if(kept < rows.size())
	{
		beginInsertRows({}, static_cast<int>(kept), static_cast<int>(rows.size()) - 1);
		m_rows += rows.mid(kept);
		endInsertRows();
	}
	m_lastCompactionSeq = maxSeq(lastCompactionSeq, scanLastCompactionSeq());
	refreshDerivedState();
	invalidateImages(removed);
	emit windowChanged();
}

QStringList ConversationModel::prependMessages(const QList<proto::Message>& older)
{
	const quint64 olderCount = static_cast<quint64>(older.size());
	const quint64 startSeq = m_loadedStart >= olderCount ? m_loadedStart - olderCount : 0;
	return prependPage(older, startSeq);
}

QStringList ConversationModel::prependPage(const QList<proto::Message>& older, quint64 startSeq)
{
	if(older.isEmpty())
	{
		return {};
	}

	emit aboutToPrependPage();

	const quint64 oldStart = m_loadedStart;
	auto [nodes, rows] = buildNodes(older, startSeq);
	const qsizetype prependedMessages = nodes.size();
	const qsizetype prependedRows = rows.size();
	QStringList evictedIds;

	beginResetModel();
	m_loadedStart = startSeq;
	nodes += m_messages;
	m_messages = std::move(nodes);
	m_totalMessages = std::max<quint64>(m_totalMessages, loadedEnd());
	rows += m_rows;
	m_rows = std::move(rows);

	if(oldStart != startSeq + static_cast<quint64>(older.size()))
	{
		qsizetype row = prependedRows;
		for(qsizetype i = prependedMessages; i < m_messages.size(); ++i)
		{
			const quint64 seq = m_loadedStart + static_cast<quint64>(i);
			for(qsizetype n = m_messages.at(i).rows(); n > 0; --n, ++row)
			{
				m_rows[row].seq = seq;
			}
		}
	}

	m_lastCompactionSeq = maxSeq(m_lastCompactionSeq, scanLastCompactionSeq());

	const qsizetype limit = maxResident();
	if(limit > 0 && m_messages.size() > limit)
	{
		const qsizetype excess = m_messages.size() - limit;
		qsizetype evictCount = 0;
		qsizetype removedRows = 0;
		while(evictCount < excess && evictCount < m_messages.size())
		{
			const qsizetype idx = m_messages.size() - 1 - evictCount;
			if(!isEnded(m_messages.at(idx).header))
			{
				break;
			}
			evictedIds.append(m_messages.at(idx).header.id);
			removedRows += m_messages.at(idx).rows();
			++evictCount;
		}
		if(evictCount > 0)
		{
			m_messages.remove(m_messages.size() - evictCount, evictCount);
			if(removedRows > 0)
			{
				m_rows.remove(m_rows.size() - removedRows, removedRows);
			}
		}
	}
	endResetModel();

	refreshDerivedState();
	emit prependedPage();
	if(!evictedIds.isEmpty())
	{
		emit messagesEvicted(evictedIds);
	}
	emit windowChanged();
	return evictedIds;
}

QStringList ConversationModel::appendPage(const QList<proto::Message>& newer, quint64 startSeq)
{
	const quint64 currentEnd = loadedEnd();
	qsizetype skip = 0;
	if(startSeq < currentEnd)
	{
		skip = std::min<qsizetype>(newer.size(), static_cast<qsizetype>(currentEnd - startSeq));
	}
	const QList<proto::Message> slice = skip > 0 ? newer.mid(skip) : newer;
	if(slice.isEmpty())
	{
		return {};
	}

	const quint64 appendStart = startSeq + static_cast<quint64>(skip);
	auto [nodes, rows] = buildNodes(slice, appendStart);
	const qsizetype first = m_rows.size();
	const bool hadRows = !m_rows.isEmpty();
	if(!rows.isEmpty())
	{
		beginInsertRows({}, static_cast<int>(first), static_cast<int>(first + rows.size()) - 1);
	}
	m_messages += nodes;
	m_totalMessages = std::max<quint64>(m_totalMessages, loadedEnd());
	if(!rows.isEmpty())
	{
		m_rows += rows;
		endInsertRows();
		if(hadRows)
		{
			notifyOpensTurn(first);
		}
	}
	m_lastCompactionSeq = maxSeq(m_lastCompactionSeq, scanLastCompactionSeq());
	refreshDerivedState();
	const QStringList evicted = trimHeadExcess();
	emit windowChanged();
	return evicted;
}

QStringList ConversationModel::trimToTail(qsizetype keepCount)
{
	if(isWindowUnlimited() || keepCount < 0 || m_messages.size() <= keepCount)
	{
		return {};
	}
	const QStringList evicted = trimHeadCount(m_messages.size() - keepCount);
	if(!evicted.isEmpty())
	{
		emit windowChanged();
	}
	return evicted;
}

QStringList ConversationModel::trimHeadCount(qsizetype maxTrim)
{
	if(maxTrim <= 0 || m_messages.isEmpty())
	{
		return {};
	}
	qsizetype evictCount = 0;
	qsizetype removedRows = 0;
	QStringList evictedIds;
	const qsizetype limit = std::min(maxTrim, m_messages.size());
	while(evictCount < limit && isEnded(m_messages.at(evictCount).header))
	{
		evictedIds.append(m_messages.at(evictCount).header.id);
		removedRows += m_messages.at(evictCount).rows();
		++evictCount;
	}
	if(evictCount == 0)
	{
		return {};
	}

	emit aboutToTrimHead();
	if(removedRows > 0)
	{
		beginRemoveRows({}, 0, static_cast<int>(removedRows) - 1);
	}
	m_messages.remove(0, evictCount);
	m_loadedStart += static_cast<quint64>(evictCount);
	if(removedRows > 0)
	{
		m_rows.remove(0, removedRows);
		endRemoveRows();
	}
	if(!m_rows.isEmpty() && removedRows > 0)
	{
		notifyOpensTurn(0);
	}
	refreshDerivedState();
	emit trimmedHead(static_cast<int>(removedRows));
	emit messagesEvicted(evictedIds);
	return evictedIds;
}

QStringList ConversationModel::trimHeadExcess()
{
	const qsizetype limit = maxResident();
	if(limit <= 0 || m_messages.size() <= limit)
	{
		return {};
	}
	return trimHeadCount(m_messages.size() - limit);
}

void ConversationModel::updateRowSeqs(qsizetype fromMessageIndex)
{
	if(fromMessageIndex >= m_messages.size())
	{
		return;
	}
	qsizetype row = firstRowOf(fromMessageIndex);
	const qsizetype firstChangedRow = row;
	qsizetype lastChangedRow = -1;
	for(qsizetype i = fromMessageIndex; i < m_messages.size(); ++i)
	{
		const quint64 seq = m_loadedStart + static_cast<quint64>(i);
		for(qsizetype n = m_messages.at(i).rows(); n > 0; --n, ++row)
		{
			if(m_rows[row].seq != seq)
			{
				m_rows[row].seq = seq;
				lastChangedRow = row;
			}
		}
	}
	if(lastChangedRow >= firstChangedRow)
	{
		emit dataChanged(index(static_cast<int>(firstChangedRow)), index(static_cast<int>(lastChangedRow)), {SeqRole});
	}
}

void ConversationModel::setMessageWindowSize(qsizetype size)
{
	m_windowSize = std::max<qsizetype>(0, size);
}

qsizetype ConversationModel::pageSize() const
{
	if(m_windowSize == 0)
	{
		return UnlimitedPageSize;
	}
	return std::min<qsizetype>(m_windowSize, MaxServerPageSize);
}

qsizetype ConversationModel::maxResident() const
{
	if(m_windowSize == 0)
	{
		return 0;
	}
	if(m_windowSize > std::numeric_limits<qsizetype>::max() / 2)
	{
		return std::numeric_limits<qsizetype>::max();
	}
	return m_windowSize * 2;
}

void ConversationModel::noteExternalMessageAdded()
{
	++m_totalMessages;
	emit windowChanged();
}

void ConversationModel::noteExternalCompaction()
{
	if(m_totalMessages == 0)
	{
		return;
	}
	m_lastCompactionSeq = maxSeq(m_lastCompactionSeq, m_totalMessages - 1);
	refreshDerivedState();
}

void ConversationModel::noteExternalMessageRemoved()
{
	const quint64 end = loadedEnd();
	if(m_totalMessages > end)
	{
		m_totalMessages = std::max<quint64>(end, m_totalMessages - 1);
		emit windowChanged();
	}
}

void ConversationModel::clampTotalToLoadedEnd()
{
	const quint64 end = loadedEnd();
	if(m_totalMessages != end)
	{
		m_totalMessages = end;
		emit windowChanged();
	}
}

void ConversationModel::setMessage(const proto::Message& message)
{
	const qsizetype existing = indexOf(message.id);
	if(existing >= 0)
	{
		replaceMessage(existing, message);
		return;
	}

	const bool isCompaction = isCompactionMessage(message);
	MessageNode node = makeNode(message);
	const QList<Block> rows = buildRows(node);
	const qsizetype first = m_rows.size();
	const quint64 seq = loadedEnd();
	if(rows.isEmpty())
	{
		m_messages.append(std::move(node));
		m_totalMessages = std::max<quint64>(m_totalMessages, loadedEnd());
		if(isCompaction)
		{
			m_lastCompactionSeq = maxSeq(m_lastCompactionSeq, seq);
			refreshDerivedState();
		}
		trimHeadExcess();
		emit windowChanged();
		return;
	}
	beginInsertRows({}, static_cast<int>(first), static_cast<int>(first + rows.size()) - 1);
	m_messages.append(std::move(node));
	m_totalMessages = std::max<quint64>(m_totalMessages, loadedEnd());
	QList<Block> tagged = rows;
	for(Block& b : tagged)
	{
		b.seq = seq;
	}
	m_rows += tagged;
	endInsertRows();
	if(isCompaction)
	{
		m_lastCompactionSeq = maxSeq(m_lastCompactionSeq, seq);
	}
	refreshDerivedState();
	trimHeadExcess();
	emit windowChanged();
}

bool ConversationModel::setPart(const QString& messageId, qsizetype index, const proto::Part& part)
{
	const qsizetype messageIndex = indexOf(messageId);
	if(messageIndex < 0)
	{
		return false;
	}
	// A gap in the indexes should not happen; appending keeps the order.
	QList<PartNode>& parts = m_messages[messageIndex].parts;
	const qsizetype partIndex = std::min(index, parts.size());
	if(partIndex < parts.size())
	{
		parts[partIndex].part = part;
	}
	else
	{
		parts.append({.part = part});
	}
	updateAfterPartChange(messageIndex, partIndex);
	return true;
}

bool ConversationModel::appendDelta(const QString& messageId, qsizetype index, const proto::Delta& delta)
{
	const qsizetype messageIndex = indexOf(messageId);
	if(messageIndex < 0)
	{
		return false;
	}
	QList<PartNode>& parts = m_messages[messageIndex].parts;
	while(parts.size() < index)
	{
		parts.append({.part = proto::TextPart{}}); // keeps the later indexes aligned
	}
	if(parts.size() == index)
	{
		parts.append({.part = newPartFor(delta.kind, index)});
	}

	proto::Part& part = parts[index].part;
	const bool isText = delta.kind != proto::Delta::Kind::ToolInput;
	if(auto* text = std::get_if<proto::TextPart>(&part); text && isText)
	{
		text->text += delta.text;
	}
	else if(auto* reasoning = std::get_if<proto::ReasoningPart>(&part); reasoning && isText)
	{
		reasoning->text += delta.text;
	}
	else if(auto* tool = std::get_if<proto::ToolPart>(&part); tool && !isText)
	{
		tool->rawInput += delta.text;
		if(tool->purpose.isEmpty())
		{
			tool->purpose = partialPurpose(tool->rawInput);
		}
	}
	else
	{
		return true; // a delta that does not fit its part has nothing to show
	}

	const MessageNode& node = m_messages.at(messageIndex);
	const bool keepsStreaming = parts[index].streaming && isPartStreaming(node.header, part, index == parts.size() - 1);
	if(node.header.role == proto::Role::Assistant && std::holds_alternative<proto::TextPart>(part) && keepsStreaming)
	{
		feedPart(messageIndex, index, delta.text);
		refresh(messageIndex);
		return true;
	}
	updateAfterPartChange(messageIndex, index);
	return true;
}

void ConversationModel::removeMessage(const QString& messageId)
{
	const qsizetype messageIndex = indexOf(messageId);
	if(messageIndex < 0)
	{
		return;
	}

	const quint64 removedSeq = m_loadedStart + static_cast<quint64>(messageIndex);
	const qsizetype first = firstRowOf(messageIndex);
	const qsizetype count = m_messages.at(messageIndex).rows();
	if(count == 0)
	{
		m_messages.remove(messageIndex);
		if(m_totalMessages > 0)
		{
			m_totalMessages = std::max<quint64>(loadedEnd(), m_totalMessages - 1);
		}
		updateRowSeqs(messageIndex);
		if(m_lastCompactionSeq)
		{
			if(*m_lastCompactionSeq == removedSeq)
			{
				m_lastCompactionSeq = scanLastCompactionSeq();
			}
			else if(*m_lastCompactionSeq > removedSeq)
			{
				--(*m_lastCompactionSeq);
			}
		}
		refreshDerivedState();
		invalidateImages({{messageId}, {}});
		emit windowChanged();
		return;
	}
	beginRemoveRows({}, static_cast<int>(first), static_cast<int>(first + count) - 1);
	m_messages.remove(messageIndex);
	if(m_totalMessages > 0)
	{
		m_totalMessages = std::max<quint64>(loadedEnd(), m_totalMessages - 1);
	}
	m_rows.remove(first, count);
	endRemoveRows();

	updateRowSeqs(messageIndex);
	if(first == 0 && !m_rows.isEmpty())
	{
		notifyOpensTurn(0);
	}
	if(m_lastCompactionSeq)
	{
		if(*m_lastCompactionSeq == removedSeq)
		{
			m_lastCompactionSeq = scanLastCompactionSeq();
		}
		else if(*m_lastCompactionSeq > removedSeq)
		{
			--(*m_lastCompactionSeq);
		}
	}
	refreshDerivedState();
	invalidateImages({{messageId}, {}});
	emit windowChanged();
}

void ConversationModel::setPendingPermissions(const QList<proto::PermissionRequest>& requests)
{
	m_permissionPreviews.clear();
	for(const proto::PermissionRequest& request : requests)
	{
		if(request.preview)
		{
			m_permissionPreviews.insert(request.callId, *request.preview);
		}
	}
	for(qsizetype i = 0; i < m_rows.size(); ++i)
	{
		if(m_rows.at(i).kind == Block::Kind::Tool && m_rows.at(i).toolStateKind == proto::ToolState::AwaitingPermission)
		{
			emitRoleChanged(i, PermissionPreviewRole);
		}
	}
}

void ConversationModel::setPermission(const proto::PermissionRequest& request)
{
	if(request.preview)
	{
		m_permissionPreviews.insert(request.callId, *request.preview);
	}
	else
	{
		m_permissionPreviews.remove(request.callId);
	}
	for(qsizetype i = 0; i < m_rows.size(); ++i)
	{
		if(m_rows.at(i).kind == Block::Kind::Tool && m_rows.at(i).callId == request.callId)
		{
			emitRoleChanged(i, PermissionPreviewRole);
		}
	}
}

void ConversationModel::resolvePermission(const QString& callId)
{
	if(!m_permissionPreviews.remove(callId))
	{
		return;
	}
	for(qsizetype i = 0; i < m_rows.size(); ++i)
	{
		if(m_rows.at(i).kind == Block::Kind::Tool && m_rows.at(i).callId == callId)
		{
			emitRoleChanged(i, PermissionPreviewRole);
		}
	}
}

std::optional<QString> ConversationModel::partText(const QString& messageId, qsizetype index) const
{
	const qsizetype messageIndex = indexOf(messageId);
	if(messageIndex < 0 || index >= m_messages.at(messageIndex).parts.size())
	{
		return std::nullopt;
	}
	const proto::Part& part = m_messages.at(messageIndex).parts.at(index).part;
	if(const auto* text = std::get_if<proto::TextPart>(&part))
	{
		return text->text;
	}
	if(const auto* reasoning = std::get_if<proto::ReasoningPart>(&part))
	{
		return reasoning->text;
	}
	return std::nullopt;
}

qsizetype ConversationModel::partCount(const QString& messageId) const
{
	const qsizetype messageIndex = indexOf(messageId);
	if(messageIndex < 0)
	{
		return -1;
	}
	return m_messages.at(messageIndex).parts.size();
}

std::optional<QString> ConversationModel::messageText(const QString& messageId) const
{
	const qsizetype messageIndex = indexOf(messageId);
	if(messageIndex < 0)
	{
		return std::nullopt;
	}
	QStringList texts;
	for(const PartNode& node : m_messages.at(messageIndex).parts)
	{
		if(const auto* text = std::get_if<proto::TextPart>(&node.part))
		{
			texts.append(text->text);
		}
	}
	return texts.join(u"\n\n"_s);
}

QString ConversationModel::lastReplyId() const
{
	for(qsizetype i = m_messages.size() - 1; i >= 0; --i)
	{
		const MessageNode& node = m_messages.at(i);
		const auto isText = [](const PartNode& part) { return std::holds_alternative<proto::TextPart>(part.part); };
		if(node.header.role == proto::Role::Assistant && std::ranges::any_of(node.parts, isText))
		{
			return node.header.id;
		}
	}
	return {};
}

QString ConversationModel::firstMessageId() const
{
	return m_messages.isEmpty() ? QString() : m_messages.first().header.id;
}

void ConversationModel::setTailError(const QString& text)
{
	m_tailError = text;
	refreshTailError();
}

void ConversationModel::refreshTailError()
{
	const bool lastMessageShowsIt = !m_messages.isEmpty() && m_messages.last().header.error == m_tailError;
	const bool shown = !m_tailError.isEmpty() && !lastMessageShowsIt;
	const int row = static_cast<int>(m_rows.size());
	if(shown && !m_tailShown)
	{
		m_tailBlock = {.kind = Block::Kind::Error, .content = m_tailError, .partIndex = -1};
		beginInsertRows({}, row, row);
		m_tailShown = true;
		endInsertRows();
	}
	else if(!shown && m_tailShown)
	{
		beginRemoveRows({}, row, row);
		m_tailShown = false;
		endRemoveRows();
	}
	else if(shown && m_tailBlock.content != m_tailError)
	{
		m_tailBlock.content = m_tailError;
		emit dataChanged(index(row), index(row), {ContentRole});
	}
}

void ConversationModel::refreshDerivedState()
{
	refreshContext();
	refreshTailError();
}

void ConversationModel::setDefaultExpansion(bool reasoning, bool tools)
{
	// "Show all" and "hide all" overrule what the user flipped one by one.
	m_expandedOverrides.clear();
	m_reasoningExpanded = reasoning;
	m_toolsExpanded = tools;
	for(qsizetype row = 0; row < m_rows.size(); ++row)
	{
		const Block& block = m_rows.at(row);
		if(isFoldableUser(block) || block.kind == Block::Kind::Reasoning || block.kind == Block::Kind::Tool)
		{
			emitRoleChanged(row, ExpandedRole);
		}
	}
}

void ConversationModel::toggleExpanded(int row)
{
	if(row < 0 || row >= m_rows.size())
	{
		return;
	}
	const Block& block = m_rows.at(row);
	const PartKey key{block.messageId, block.partIndex};
	m_expandedOverrides.insert(key, !isExpanded(block));
	emitRoleChanged(row, ExpandedRole);
}

void ConversationModel::toggleShowAll(int row)
{
	if(row < 0 || row >= m_rows.size())
	{
		return;
	}
	const Block& block = m_rows.at(row);
	const PartKey key{block.messageId, block.partIndex};
	if(!m_shownAll.remove(key))
	{
		m_shownAll.insert(key);
	}
	emitRoleChanged(row, ShowAllRole);
}

void ConversationModel::emitRoleChanged(qsizetype row, int role)
{
	const QModelIndex changed = index(static_cast<int>(row));
	emit dataChanged(changed, changed, {role});
}

std::optional<quint64> ConversationModel::scanLastCompactionSeq() const
{
	for(qsizetype i = m_messages.size() - 1; i >= 0; --i)
	{
		if(isCompactionMessage(m_messages.at(i).header))
		{
			return m_loadedStart + static_cast<quint64>(i);
		}
	}
	return std::nullopt;
}

void ConversationModel::refreshContext()
{
	qsizetype row = 0;
	for(qsizetype i = 0; i < m_messages.size(); ++i)
	{
		const quint64 seq = m_loadedStart + static_cast<quint64>(i);
		const bool stale = m_lastCompactionSeq.has_value() && seq < *m_lastCompactionSeq;
		const bool contextStart = m_lastCompactionSeq.has_value() && seq == *m_lastCompactionSeq && seq > 0;
		for(qsizetype n = m_messages.at(i).rows(); n > 0; --n, ++row)
		{
			Block& block = m_rows[row];
			QList<int> roles;
			if(block.stale != stale)
			{
				roles.append(StaleRole);
			}
			if(block.contextStart != contextStart)
			{
				roles.append(ContextStartRole);
			}
			if(roles.isEmpty())
			{
				continue;
			}
			block.stale = stale;
			block.contextStart = contextStart;
			const QModelIndex changed = index(static_cast<int>(row));
			emit dataChanged(changed, changed, roles);
		}
	}
}

ConversationModel::MessageNode ConversationModel::makeNode(proto::Message message)
{
	MessageNode node;
	for(proto::Part& part : message.parts)
	{
		node.parts.append({.part = std::move(part)});
	}
	message.parts.clear();
	node.header = std::move(message);
	return node;
}

int ConversationModel::firstRowForSeq(quint64 seq) const
{
	if(seq < m_loadedStart || seq >= loadedEnd())
	{
		return -1;
	}
	return static_cast<int>(firstRowOf(static_cast<qsizetype>(seq - m_loadedStart)));
}

int ConversationModel::rowCountForSeq(quint64 seq) const
{
	if(seq < m_loadedStart || seq >= loadedEnd())
	{
		return 0;
	}
	return static_cast<int>(m_messages.at(static_cast<qsizetype>(seq - m_loadedStart)).rows());
}

int ConversationModel::seqForRow(int row) const
{
	if(row < 0 || row >= m_rows.size())
	{
		return -1;
	}
	qsizetype cursor = 0;
	for(qsizetype i = 0; i < m_messages.size(); ++i)
	{
		cursor += m_messages.at(i).rows();
		if(row < cursor)
		{
			return static_cast<int>(m_loadedStart + static_cast<quint64>(i));
		}
	}
	return -1;
}

// Most updates are at the end of the conversation, so search from there.
qsizetype ConversationModel::indexOf(const QString& messageId) const
{
	for(qsizetype i = m_messages.size() - 1; i >= 0; --i)
	{
		if(m_messages.at(i).header.id == messageId)
		{
			return i;
		}
	}
	return -1;
}

std::optional<quint64> ConversationModel::seqOfMessage(const QString& messageId) const
{
	if(messageId.isEmpty())
	{
		return std::nullopt;
	}
	const qsizetype idx = indexOf(messageId);
	if(idx < 0)
	{
		return std::nullopt;
	}
	return m_loadedStart + static_cast<quint64>(idx);
}

std::optional<quint64> ConversationModel::findToolMatchSeq(const QString& kind, const QString& needle) const
{
	if(kind.isEmpty() || needle.isEmpty())
	{
		return std::nullopt;
	}
	for(qsizetype i = m_messages.size() - 1; i >= 0; --i)
	{
		const MessageNode& node = m_messages.at(i);
		if(node.header.role != proto::Role::Assistant)
		{
			continue;
		}
		for(qsizetype p = node.parts.size() - 1; p >= 0; --p)
		{
			if(const auto* tool = std::get_if<proto::ToolPart>(&node.parts.at(p).part))
			{
				if(partMatchesToolTarget(*tool, kind, needle))
				{
					return m_loadedStart + static_cast<quint64>(i);
				}
			}
		}
	}
	return std::nullopt;
}

qsizetype ConversationModel::firstRowOf(qsizetype messageIndex) const
{
	qsizetype first = m_rows.size();
	for(qsizetype i = m_messages.size() - 1; i >= messageIndex; --i)
	{
		first -= m_messages.at(i).rows();
	}
	return first;
}

qsizetype ConversationModel::firstRowOfPart(qsizetype messageIndex, qsizetype partIndex) const
{
	qsizetype first = firstRowOf(messageIndex);
	const QList<PartNode>& parts = m_messages.at(messageIndex).parts;
	for(qsizetype i = 0; i < partIndex; ++i)
	{
		first += parts.at(i).rows;
	}
	return first;
}

QList<Block> ConversationModel::buildRows(MessageNode& node)
{
	node.partRows = 0;
	QList<Block> rows;
	const bool isAssistant = node.header.role == proto::Role::Assistant;
	for(qsizetype i = 0; isAssistant && i < node.parts.size(); ++i)
	{
		PartNode& part = node.parts[i];
		part.streaming = isPartStreaming(node.header, part.part, i == node.parts.size() - 1);
		part.splitter = {};
		const QList<Block> blocks = assistantPartBlocks(node.header, i, part.part, part.streaming, part.splitter);
		part.rows = blocks.size();
		node.partRows += part.rows;
		rows += blocks;
	}
	const QList<Block> own = ownBlocks(node);
	node.ownRows = own.size();
	return rows + own;
}

QList<Block> ConversationModel::ownBlocks(const MessageNode& node)
{
	const QList<Block> content = node.header.role == proto::Role::User ? userBlocks(node.header, partsOf(node.parts)) : errorBlocks(node.header);
	return content + metaBlocks(node.header);
}

void ConversationModel::rebuildPart(qsizetype messageIndex, qsizetype partIndex)
{
	MessageNode& node = m_messages[messageIndex];
	PartNode& part = node.parts[partIndex];
	const qsizetype first = firstRowOfPart(messageIndex, partIndex);

	part.streaming = isPartStreaming(node.header, part.part, partIndex == node.parts.size() - 1);
	part.splitter = {};
	QList<Block> blocks = assistantPartBlocks(node.header, partIndex, part.part, part.streaming, part.splitter);
	const quint64 seq = m_loadedStart + static_cast<quint64>(messageIndex);
	for(Block& b : blocks)
	{
		b.seq = seq;
	}
	replaceRows(first, part.rows, blocks);
	node.partRows += blocks.size() - part.rows;
	part.rows = blocks.size();
}

void ConversationModel::rebuildOwnRows(qsizetype messageIndex)
{
	MessageNode& node = m_messages[messageIndex];
	const qsizetype first = firstRowOf(messageIndex) + node.partRows;

	QList<Block> rows = ownBlocks(node);
	const quint64 seq = m_loadedStart + static_cast<quint64>(messageIndex);
	for(Block& b : rows)
	{
		b.seq = seq;
	}
	replaceRows(first, node.ownRows, rows);
	node.ownRows = rows.size();
}

void ConversationModel::refresh(qsizetype messageIndex)
{
	const MessageNode& node = m_messages.at(messageIndex);
	for(qsizetype i = 0; i < node.parts.size(); ++i)
	{
		const bool streaming = isPartStreaming(node.header, node.parts.at(i).part, i == node.parts.size() - 1);
		if(streaming != node.parts.at(i).streaming)
		{
			rebuildPart(messageIndex, i);
		}
	}
}

// The new rows are diffed against the old ones as a whole: a message has few blocks, and
// a change in the middle is rare.
void ConversationModel::replaceMessage(qsizetype messageIndex, proto::Message message)
{
	const qsizetype first = firstRowOf(messageIndex);
	const qsizetype oldPartRows = m_messages.at(messageIndex).partRows;
	const qsizetype oldOwnRows = m_messages.at(messageIndex).ownRows;

	MessageNode node = makeNode(std::move(message));
	QList<Block> rows = buildRows(node);
	const quint64 seq = m_loadedStart + static_cast<quint64>(messageIndex);
	for(Block& b : rows)
	{
		b.seq = seq;
	}
	// Parts and the rows after them are diffed apart, so a new part is inserted between them
	// instead of turning the last row into something else.
	const qsizetype partRows = node.partRows;
	m_messages[messageIndex] = std::move(node);
	replaceRows(first, oldPartRows, rows.first(partRows));
	replaceRows(first + partRows, oldOwnRows, rows.mid(partRows));
	if(isCompactionMessage(m_messages.at(messageIndex).header))
	{
		m_lastCompactionSeq = maxSeq(m_lastCompactionSeq, seq);
	}
	refreshDerivedState();
}

void ConversationModel::feedPart(qsizetype messageIndex, qsizetype partIndex, const QString& text)
{
	MessageNode& node = m_messages[messageIndex];
	PartNode& part = node.parts[partIndex];
	const qsizetype first = firstRowOfPart(messageIndex, partIndex);

	QList<Block> blocks = m_rows.mid(first, part.rows);
	feedText(blocks, part.splitter, node.header, partIndex, text);
	const quint64 seq = m_loadedStart + static_cast<quint64>(messageIndex);
	for(Block& b : blocks)
	{
		b.seq = seq;
	}
	replaceRows(first, part.rows, blocks);
	node.partRows += blocks.size() - part.rows;
	part.rows = blocks.size();
}

void ConversationModel::updateAfterPartChange(qsizetype messageIndex, qsizetype partIndex)
{
	if(m_messages.at(messageIndex).header.role == proto::Role::User)
	{
		rebuildOwnRows(messageIndex);
		return;
	}
	rebuildPart(messageIndex, partIndex);
	refresh(messageIndex); // a new part ends the streaming of the one before
}

void ConversationModel::replaceRows(qsizetype first, qsizetype oldCount, const QList<Block>& incoming)
{
	// Match before mutating m_rows: inserting an earlier fence may shift an entire later part.
	QList<Block> fresh = incoming;
	PreviewRows previews;
	const qsizetype common = std::min(oldCount, fresh.size());
	QSet<QString> discarded;
	bool galleryChanged = false;
	for(qsizetype i = 0; i < oldCount; ++i)
	{
		const Block& old = m_rows.at(first + i);
		if(!old.previewContext.isEmpty())
		{
			previews.insert(previewKey(old), &old);
		}
	}
	if(!previews.isEmpty())
	{
		for(Block& row : fresh)
		{
			inheritPreview(row, previews);
		}
		for(const Block* old : std::as_const(previews))
		{
			if(!m_pacing.contains({old->messageId, old->partIndex}))
			{
				discarded.insert(previewPart(old->messageId, old->partIndex));
			}
		}
	}
	for(qsizetype i = 0; i < common; ++i)
	{
		// The position in the conversation is not the builders' to say, see refreshContext().
		Block row = fresh.at(i);
		const Block& previous = m_rows.at(first + i);
		row.stale = previous.stale;
		row.contextStart = previous.contextStart;
		if(row.kind == previous.kind && row.sourceKind == previous.sourceKind && row.content == previous.content
		   && row.toolName == previous.toolName && row.inputJson == previous.inputJson)
		{
			row.richBlocksCache = previous.richBlocksCache;
		}
		const QList<int> roles = changedRoles(previous, row);
		if(roles.isEmpty())
		{
			continue;
		}
		if(roles.contains(ImagesRole) || (roles.contains(PreviewContextRole) && !m_pacing.contains({row.messageId, row.partIndex})))
		{
			galleryChanged = true;
		}
		m_rows[first + i] = std::move(row);
		const QModelIndex changed = index(static_cast<int>(first + i));
		emit dataChanged(changed, changed, roles);
	}

	if(fresh.size() > oldCount)
	{
		beginInsertRows({}, static_cast<int>(first + oldCount), static_cast<int>(first + fresh.size()) - 1);
		// A row added inside a message is stale like the rows next to it.
		const bool stale = first + oldCount > 0 && m_rows.at(first + oldCount - 1).stale;
		for(qsizetype i = oldCount; i < fresh.size(); ++i)
		{
			m_rows.insert(first + i, fresh.at(i));
			m_rows[first + i].stale = stale;
		}
		endInsertRows();
	}
	else if(fresh.size() < oldCount)
	{
		beginRemoveRows({}, static_cast<int>(first + fresh.size()), static_cast<int>(first + oldCount) - 1);
		m_rows.remove(first + fresh.size(), oldCount - fresh.size());
		endRemoveRows();
	}
	invalidateImages({{}, discarded.values()});
	if(galleryChanged && discarded.isEmpty())
	{
		emit previewImagesChanged();
	}
}

void ConversationModel::notifyOpensTurn(qsizetype row)
{
	const QModelIndex changed = index(static_cast<int>(row));
	emit dataChanged(changed, changed, {OpensTurnRole});
}

void ConversationModel::setPreviewPacing(const QString& messageId, qsizetype partIndex, bool pacing)
{
	const PartKey key{messageId, partIndex};
	if(pacing == m_pacing.contains(key))
	{
		return;
	}
	if(pacing)
	{
		m_pacing.insert(key);
	}
	else
	{
		m_pacing.remove(key);
	}
	const qsizetype messageIndex = indexOf(messageId);
	if(messageIndex < 0 || partIndex >= m_messages.at(messageIndex).parts.size())
	{
		return;
	}
	const qsizetype first = firstRowOfPart(messageIndex, partIndex);
	const qsizetype count = m_messages.at(messageIndex).parts.at(partIndex).rows;
	bool changed = false;
	for(qsizetype i = first; i < first + count; ++i)
	{
		if(!m_rows.at(i).previewContext.isEmpty())
		{
			changed = true;
			emitRoleChanged(i, PreviewContextRole);
		}
	}
	if(changed && pacing)
	{
		emit previewPartsEvicted({previewPart(messageId, partIndex)});
	}
	if(changed)
	{
		emit previewImagesChanged();
	}
}

void ConversationModel::setPreviewImages(int row, const QString& messageId, int partIndex, const QVariantList& entries)
{
	if(row < 0 || row >= m_rows.size() || entries.isEmpty() || m_pacing.contains({messageId, partIndex}))
	{
		return;
	}
	Block& block = m_rows[row];
	const QVariantMap first = entries.first().toMap();
	if(block.messageId != messageId || block.partIndex != partIndex || block.previewContext.isEmpty()
	   || block.previewContext.value(u"segment"_s) != first.value(u"segment"_s)
	   || block.previewContext.value(u"revision"_s) != first.value(u"revision"_s))
	{
		return;
	}
	const int cell = first.value(u"cell"_s).toInt();
	if(block.previewImages.value(cell) != entries)
	{
		block.previewImages.insert(cell, entries);
		emit previewImagesChanged();
	}
}

namespace
{

void indexCell(const Block& block, int cell, const QString& text)
{
	if(block.previewImages.contains(cell) || !text.contains(u"!["))
	{
		return;
	}
	const auto references = block.previewContext.value(u"references"_s).value<ImageReferences>();
	const auto images = imageIndex(text, references);
	QVariantList entries;
	for(const auto& image : images)
	{
		const QString id = previewId(block.messageId, static_cast<int>(block.partIndex), image);
		const QString name = image.alt.isEmpty() ? QCoreApplication::translate("MarkdownDocument", "Image") : image.alt;
		entries.append(previewPicture(block.previewContext, id, name, cell, entries.size()));
	}
	block.previewImages.insert(cell, entries);
}

void indexPreviews(const Block& block)
{
	if(block.kind == Block::Kind::Markdown)
	{
		indexCell(block, 0, block.content);
		return;
	}
	int cell = 0;
	for(const QString& title : block.tableHeaders)
	{
		indexCell(block, cell++, title);
	}
	for(const QStringList& row : block.tableRows)
	{
		for(const QString& text : row)
		{
			indexCell(block, cell++, text);
		}
	}
}

} // namespace

QVariantList ConversationModel::allImages(bool previews) const
{
	QVariantList list;
	for(const Block& block : m_rows)
	{
		if(block.kind == Block::Kind::Image || block.kind == Block::Kind::Tool)
		{
			list.append(imagesToVariant(block.images));
		}
		if(!previews || block.previewContext.isEmpty() || m_pacing.contains({block.messageId, block.partIndex}))
		{
			continue;
		}
		indexPreviews(block);
		for(const QVariantList& cell : std::as_const(block.previewImages))
		{
			list.append(cell);
		}
	}
	return list;
}

bool messageMatchesToolTarget(const proto::Message& message, QStringView kind, QStringView needle)
{
	if(message.role != proto::Role::Assistant || kind.isEmpty() || needle.isEmpty())
	{
		return false;
	}
	for(qsizetype i = message.parts.size() - 1; i >= 0; --i)
	{
		if(const auto* tool = std::get_if<proto::ToolPart>(&message.parts.at(i)))
		{
			if(partMatchesToolTarget(*tool, kind, needle))
			{
				return true;
			}
		}
	}
	return false;
}

} // namespace refgui::session
