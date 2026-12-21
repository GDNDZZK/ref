#include "proto/parse.h"
#include "proto/parse_internal.h"

#include <array>
#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::proto
{

bool isFinal(ToolState state)
{
	switch(state)
	{
	case ToolState::Done:
	case ToolState::Error:
	case ToolState::Denied:
	case ToolState::Cancelled:
		return true;
	case ToolState::Streaming:
	case ToolState::AwaitingPermission:
	case ToolState::Delayed:
	case ToolState::Running:
		return false;
	}
	Q_UNREACHABLE_RETURN(false);
}

namespace json
{
namespace
{

TodoStatus readTodoStatus(const Fields& fields)
{
	static constexpr std::array<std::pair<QLatin1StringView, TodoStatus>, 4> names{{
		{"pending"_L1, TodoStatus::Pending},
		{"in_progress"_L1, TodoStatus::InProgress},
		{"completed"_L1, TodoStatus::Completed},
		{"cancelled"_L1, TodoStatus::Cancelled},
	}};
	return readEnum(fields.childPath("status"_L1), fields.string("status"_L1), names);
}

SessionStatus readSessionStatus(const Fields& fields)
{
	static constexpr std::array<std::pair<QLatin1StringView, SessionStatus::State>, 7> names{{
		{"idle"_L1, SessionStatus::State::Idle},
		{"busy"_L1, SessionStatus::State::Busy},
		{"running"_L1, SessionStatus::State::Running},
		{"waiting_permission"_L1, SessionStatus::State::WaitingPermission},
		{"waiting_question"_L1, SessionStatus::State::WaitingQuestion},
		{"retrying"_L1, SessionStatus::State::Retrying},
		{"compacting"_L1, SessionStatus::State::Compacting},
	}};
	SessionStatus status;
	status.state = readEnum(fields.childPath("state"_L1), fields.string("state"_L1), names);
	if(status.state == SessionStatus::State::Retrying)
	{
		status.attempt = static_cast<quint32>(fields.integer("attempt"_L1));
		status.nextAt = fields.integer("next_at"_L1);
		status.error = fields.string("error"_L1);
	}
	return status;
}

ContextUsage readContextUsage(const Fields& fields)
{
	return {.used = fields.unsignedOr("used"_L1, 0),
	        .max = fields.unsignedOr("max"_L1, 0),
	        .recommend = fields.unsignedOr("recommend"_L1, 0),
	        .autoCompact = fields.unsignedOr("auto"_L1, 0)};
}

Usage readUsage(const Fields& fields)
{
	return {.input = fields.unsignedInteger("input"_L1),
	        .output = fields.unsignedInteger("output"_L1),
	        .cacheRead = fields.unsignedInteger("cache_read"_L1),
	        .cacheWrite = fields.unsignedInteger("cache_write"_L1),
	        .reasoning = fields.unsignedOr("reasoning"_L1, 0)};
}

MessageSource readMessageSource(const Fields& fields)
{
	static constexpr std::array<std::pair<QLatin1StringView, MessageSource::Kind>, 7> names{{
		{"human"_L1, MessageSource::Kind::Human},
		{"peer"_L1, MessageSource::Kind::Peer},
		{"spawn"_L1, MessageSource::Kind::Spawn},
		{"reminder"_L1, MessageSource::Kind::Reminder},
		{"compaction"_L1, MessageSource::Kind::Compaction},
		{"shell"_L1, MessageSource::Kind::Shell},
		{"instructions"_L1, MessageSource::Kind::Instructions},
	}};
	MessageSource source;
	source.kind = readEnum(fields.childPath("kind"_L1), fields.string("kind"_L1), names);
	const bool hasSender = source.kind == MessageSource::Kind::Peer || source.kind == MessageSource::Kind::Spawn;
	if(hasSender)
	{
		source.fromId = fields.string("from_id"_L1);
		source.fromName = fields.string("from_name"_L1);
	}
	if(source.kind == MessageSource::Kind::Peer)
	{
		source.msgId = fields.string("msg_id"_L1);
	}
	if(source.kind == MessageSource::Kind::Instructions)
	{
		const QJsonArray paths = fields.arrayOrEmpty("paths"_L1);
		source.paths.reserve(paths.size());
		for(qsizetype i = 0; i < paths.size(); ++i)
		{
			if(!paths.at(i).isString())
			{
				fail(fields.childPath("paths"_L1) + u"[%1]"_s.arg(i), u"expected a string"_s);
			}
			source.paths.append(paths.at(i).toString());
		}
	}
	return source;
}

ToolPart readToolPart(const Fields& fields)
{
	ToolPart tool;
	tool.callId = fields.string("call_id"_L1);
	tool.name = fields.string("name"_L1);
	tool.purpose = fields.optionalString("purpose"_L1).value_or(QString());
	tool.input = fields.value("input"_L1);
	tool.rawInput = fields.optionalString("raw_input"_L1).value_or(QString());
	tool.state = readToolState(fields.childPath("state"_L1), fields.value("state"_L1));
	tool.output = fields.optionalString("output"_L1);
	tool.meta = fields.value("meta"_L1);
	tool.images = fields.listOrEmpty<ImageData>("images"_L1, readImageData);
	tool.time = fields.integerOr("time"_L1, 0);
	tool.timeEnd = fields.optionalInteger("time_end"_L1);
	tool.runAt = fields.optionalInteger("run_at"_L1);
	tool.providerData = fields.value("provider_data"_L1);
	return tool;
}

Role readRole(const Fields& fields)
{
	static constexpr std::array<std::pair<QLatin1StringView, Role>, 2> roles{{
		{"user"_L1, Role::User},
		{"assistant"_L1, Role::Assistant},
	}};
	return readEnum(fields.childPath("role"_L1), fields.string("role"_L1), roles);
}

PartLayoutMeta readPartLayoutMeta(const Fields& fields)
{
	PartLayoutMeta meta;
	meta.kind = fields.string("kind"_L1);
	meta.chars = static_cast<quint32>(fields.unsignedOr("chars"_L1, 0));
	meta.lines = static_cast<quint32>(fields.unsignedOr("lines"_L1, 0));
	meta.codeBlocks = static_cast<quint16>(fields.unsignedOr("code_blocks"_L1, 0));
	meta.codeLines = static_cast<quint32>(fields.unsignedOr("code_lines"_L1, 0));
	meta.tables = static_cast<quint16>(fields.unsignedOr("tables"_L1, 0));
	meta.tool = fields.optionalString("tool"_L1);
	meta.toolLines = static_cast<quint16>(fields.unsignedOr("tool_lines"_L1, 0));
	if(const std::optional<qint64> width = fields.optionalInteger("width"_L1))
	{
		meta.width = static_cast<quint32>(*width);
	}
	if(const std::optional<qint64> height = fields.optionalInteger("height"_L1))
	{
		meta.height = static_cast<quint32>(*height);
	}
	return meta;
}

StashMember readStashMember(const Fields& fields)
{
	return {.sessionId = fields.string("session_id"_L1),
	        .position = static_cast<quint32>(fields.unsignedInteger("position"_L1)),
	        .info = readSessionInfo(fields.child("info"_L1))};
}

SessionGoal readSessionGoal(const Fields& fields)
{
	SessionGoal goal;
	goal.text = fields.optionalString("text"_L1).value_or(QString());
	const QJsonArray files = fields.arrayOrEmpty("files"_L1);
	goal.files.reserve(files.size());
	for(qsizetype i = 0; i < files.size(); ++i)
	{
		if(!files.at(i).isString())
		{
			fail(fields.childPath("files"_L1) + u"[%1]"_s.arg(i), u"expected a string"_s);
		}
		goal.files.append(files.at(i).toString());
	}
	return goal;
}

GoalInjection readGoalInjection(const Fields& fields)
{
	return {.text = fields.string("text"_L1),
	        .images = fields.listOrEmpty<ImageData>("images"_L1, readImageData)};
}

} // namespace

ImageData readImageData(const Fields& fields)
{
	ImageData image{.mime = fields.string("mime"_L1), .data = fields.string("data"_L1), .id = fields.optionalString("id"_L1)};
	if(const std::optional<qint64> size = fields.optionalInteger("size"_L1))
	{
		image.size = static_cast<quint64>(*size);
	}
	return image;
}

ToolState readToolState(const QString& path, const QJsonValue& value)
{
	static constexpr std::array<std::pair<QLatin1StringView, ToolState>, 8> names{{
		{"streaming"_L1, ToolState::Streaming},
		{"awaiting_permission"_L1, ToolState::AwaitingPermission},
		{"delayed"_L1, ToolState::Delayed},
		{"running"_L1, ToolState::Running},
		{"done"_L1, ToolState::Done},
		{"error"_L1, ToolState::Error},
		{"denied"_L1, ToolState::Denied},
		{"cancelled"_L1, ToolState::Cancelled},
	}};
	if(!value.isString())
	{
		fail(path, u"expected a string"_s);
	}
	return readEnum(path, value.toString(), names);
}

ModelRef readModelRef(const Fields& fields)
{
	return {.provider = fields.string("provider"_L1), .model = fields.string("model"_L1), .variant = fields.optionalString("variant"_L1)};
}

SessionInfo readSessionInfo(const Fields& fields)
{
	SessionInfo info;
	info.id = fields.string("id"_L1);
	info.name = fields.string("name"_L1);
	info.title = fields.string("title"_L1);
	info.agent = fields.string("agent"_L1);
	info.model = readModelRef(fields.child("model"_L1));
	info.cwd = fields.string("cwd"_L1);
	info.createdAt = fields.integer("created_at"_L1);
	info.updatedAt = fields.integer("updated_at"_L1);
	info.status = readSessionStatus(fields.child("status"_L1));
	info.attached = static_cast<quint32>(fields.integer("attached"_L1));
	info.live = fields.booleanOr("live"_L1, false);
	info.parent = fields.optionalString("parent"_L1);
	info.mustReport = fields.booleanOr("must_report"_L1, false);
	if(const std::optional<Fields> context = fields.optionalChild("context"_L1))
	{
		info.context = readContextUsage(*context);
	}
	info.todos = fields.listOrEmpty<Todo>("todos"_L1, [](const Fields& todo) {
		return Todo{.content = todo.string("content"_L1), .status = readTodoStatus(todo)};
	});
	info.busySince = fields.optionalInteger("busy_since"_L1);
	info.lastError = fields.optionalString("last_error"_L1);
	info.pinnedAt = fields.optionalInteger("pinned_at"_L1);
	info.closedAt = fields.optionalInteger("closed_at"_L1);
	if(const std::optional<Fields> goal = fields.optionalChild("goal"_L1))
	{
		info.goal = readSessionGoal(*goal);
	}
	return info;
}
Part readPart(const Fields& fields)
{
	const QString type = fields.string("type"_L1);
	if(type == "text"_L1)
	{
		return TextPart{.text = fields.string("text"_L1), .time = fields.integerOr("time"_L1, 0)};
	}
	if(type == "reasoning"_L1)
	{
		return ReasoningPart{.text = fields.string("text"_L1),
		                     .time = fields.integerOr("time"_L1, 0),
		                     .timeEnd = fields.optionalInteger("time_end"_L1),
		                     .providerData = fields.value("provider_data"_L1)};
	}
	if(type == "image"_L1)
	{
		return ImagePart{.image = readImageData(fields), .name = fields.optionalString("name"_L1)};
	}
	if(type == "tool"_L1)
	{
		return readToolPart(fields);
	}
	return UnknownPart{.type = type};
}

Message readMessage(const Fields& fields)
{
	Message message;
	message.id = fields.string("id"_L1);
	message.role = readRole(fields);
	message.time = fields.integer("time"_L1);
	message.timeEnd = fields.optionalInteger("time_end"_L1);
	if(const std::optional<Fields> source = fields.optionalChild("source"_L1))
	{
		message.source = readMessageSource(*source);
	}
	message.parts = fields.list<Part>("parts"_L1, readPart);
	if(const std::optional<Fields> model = fields.optionalChild("model"_L1))
	{
		message.model = readModelRef(*model);
	}
	message.agent = fields.optionalString("agent"_L1);
	if(const std::optional<Fields> usage = fields.optionalChild("usage"_L1))
	{
		message.usage = readUsage(*usage);
	}
	message.error = fields.optionalString("error"_L1);
	if(const std::optional<Fields> goalContext = fields.optionalChild("goal_context"_L1))
	{
		message.goalContext = readGoalInjection(*goalContext);
	}
	return message;
}

QList<Message> readMessages(const Fields& fields, QLatin1StringView key)
{
	return fields.list<Message>(key, readMessage);
}

NamedImage readNamedImage(const Fields& fields)
{
	return {.mime = fields.string("mime"_L1), .data = fields.string("data"_L1), .name = fields.optionalString("name"_L1)};
}

std::optional<EditPreview> readEditPreview(const Fields& fields)
{
	const std::optional<Fields> preview = fields.optionalChild("preview"_L1);
	if(!preview)
	{
		return std::nullopt;
	}
	return EditPreview{.diff = preview->string("diff"_L1),
	                   .added = static_cast<quint32>(preview->unsignedInteger("added"_L1)),
	                   .removed = static_cast<quint32>(preview->unsignedInteger("removed"_L1)),
	                   .truncated = preview->booleanOr("truncated"_L1, false)};
}

PermissionRequest readPermissionRequest(const Fields& fields)
{
	return {.sessionId = fields.string("session_id"_L1),
	        .messageId = fields.string("message_id"_L1),
	        .callId = fields.string("call_id"_L1),
	        .tool = fields.string("tool"_L1),
	        .purpose = fields.string("purpose"_L1),
	        .input = fields.value("input"_L1),
	        .time = fields.integer("time"_L1),
	        .preview = readEditPreview(fields)};
}

QuestionOption readQuestionOption(const Fields& fields)
{
	return {.label = fields.string("label"_L1), .description = fields.string("description"_L1), .isDefault = fields.booleanOr("default"_L1, false)};
}

Question readQuestion(const Fields& fields)
{
	return {.question = fields.string("question"_L1),
	        .header = fields.string("header"_L1),
	        .options = fields.list<QuestionOption>("options"_L1, readQuestionOption),
	        .multiple = fields.booleanOr("multiple"_L1, false),
	        .custom = fields.booleanOr("custom"_L1, true)};
}

QuestionRequest readQuestionRequest(const Fields& fields)
{
	return {.sessionId = fields.string("session_id"_L1),
	        .messageId = fields.string("message_id"_L1),
	        .callId = fields.string("call_id"_L1),
	        .questions = fields.list<Question>("questions"_L1, readQuestion),
	        .time = fields.integer("time"_L1)};
}

MessageLayoutMeta readMessageLayoutMeta(const Fields& fields)
{
	return {.seq = fields.unsignedInteger("seq"_L1),
	        .id = fields.string("id"_L1),
	        .role = readRole(fields),
	        .sourceKind = fields.optionalString("source_kind"_L1).value_or(QString()),
	        .hasError = fields.booleanOr("has_error"_L1, false),
	        .parts = fields.listOrEmpty<PartLayoutMeta>("parts"_L1, readPartLayoutMeta)};
}

StashGroup readStashGroup(const Fields& fields)
{
	return {.id = fields.string("id"_L1),
	        .name = fields.string("name"_L1),
	        .locked = fields.booleanOr("locked"_L1, false),
	        .createdAt = fields.integer("created_at"_L1),
	        .updatedAt = fields.integer("updated_at"_L1),
	        .members = fields.listOrEmpty<StashMember>("members"_L1, readStashMember)};
}

} // namespace json

Parsed<Part> parsePart(const QJsonObject& part)
{
	return json::guarded([&] { return json::readPart(json::Fields(part, u"part"_s)); });
}

Parsed<Message> parseMessage(const QJsonObject& message)
{
	return json::guarded([&] { return json::readMessage(json::Fields(message, u"message"_s)); });
}

Parsed<ToolState> parseToolState(const QJsonValue& state)
{
	return json::guarded([&] { return json::readToolState(u"tool state"_s, state); });
}

Parsed<SessionInfo> parseSessionInfo(const QJsonObject& info)
{
	return json::guarded([&] { return json::readSessionInfo(json::Fields(info, u"session"_s)); });
}

Parsed<InstanceInfo> parseInstanceInfo(const QJsonObject& instance)
{
	return json::guarded([&] {
		const json::Fields fields(instance, u"instance"_s);
		return InstanceInfo{.pid = static_cast<quint32>(fields.integer("pid"_L1)),
		                    .port = static_cast<quint16>(fields.integer("port"_L1)),
		                    .bind = fields.string("bind"_L1),
		                    .startedAt = fields.integer("started_at"_L1),
		                    .token = fields.string("token"_L1)};
	});
}

} // namespace refgui::proto
