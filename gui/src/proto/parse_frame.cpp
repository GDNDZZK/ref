#include "proto/parse.h"
#include "proto/notify_kind.h"
#include "proto/parse_internal.h"
#include <algorithm>
#include <cmath>
#include <limits>
using namespace Qt::StringLiterals;

namespace refgui::proto
{
namespace json
{
namespace
{

// The error of a failed response that does not say why, so the user never sees an empty one.
const QString ResponseWithoutOk = u"the backend sent a response without ok"_s;
const QString ResponseWithoutReason = u"the backend gave no reason"_s;

std::optional<quint64> readOptionalSeq(const Fields& fields, QLatin1StringView key)
{
	const QJsonValue found = fields.value(key);
	if(!found.isDouble())
	{
		return std::nullopt;
	}
	const double asDouble = found.toDouble();
	const qint64 asInt = found.toInteger();
	if(asInt < 0 || !std::isfinite(asDouble) || static_cast<double>(asInt) != asDouble)
	{
		return std::nullopt;
	}
	return static_cast<quint64>(asInt);
}

Delta readDelta(const Fields& fields)
{
	static constexpr std::array<std::pair<QLatin1StringView, Delta::Kind>, 3> names{{
		{"text"_L1, Delta::Kind::Text},
		{"reasoning"_L1, Delta::Kind::Reasoning},
		{"tool_input"_L1, Delta::Kind::ToolInput},
	}};
	const Delta::Kind kind = readEnum(fields.childPath("type"_L1), fields.string("type"_L1), names);
	return {.kind = kind, .text = fields.string("text"_L1)};
}

SessionEvent readSessionEvent(const Fields& fields)
{
	const QString type = fields.string("type"_L1);
	if(type == "info"_L1)
	{
		return InfoEvent{.info = readSessionInfo(fields.child("info"_L1))};
	}
	if(type == "message"_L1)
	{
		return MessageEvent{.message = readMessage(fields.child("message"_L1))};
	}
	if(type == "part"_L1)
	{
		return PartEvent{.messageId = fields.string("message_id"_L1),
		                 .index = fields.integer("index"_L1),
		                 .part = readPart(fields.child("part"_L1))};
	}
	if(type == "delta"_L1)
	{
		return DeltaEvent{.messageId = fields.string("message_id"_L1),
		                  .index = fields.integer("index"_L1),
		                  .delta = readDelta(fields.child("delta"_L1))};
	}
	if(type == "removed"_L1)
	{
		return RemovedEvent{.messageId = fields.string("message_id"_L1)};
	}
	if(type == "reset"_L1)
	{
		return ResetEvent{.messages = readMessages(fields, "messages"_L1),
		                  .moreBefore = fields.booleanOr("more_before"_L1, false),
		                  .totalMessages = fields.unsignedOr("total_messages"_L1, 0),
		                  .startSeq = fields.unsignedOr("start_seq"_L1, 0),
		                  .layoutMetas = fields.listOrEmpty<MessageLayoutMeta>("layout_metas"_L1, readMessageLayoutMeta),
		                  .lastCompactionSeq = readOptionalSeq(fields, "last_compaction_seq"_L1)};
	}
	if(type == "permission"_L1)
	{
		return PermissionEvent{.request = readPermissionRequest(fields.child("request"_L1))};
	}
	if(type == "permission_resolved"_L1)
	{
		return PermissionResolvedEvent{.callId = fields.string("call_id"_L1)};
	}
	if(type == "question"_L1)
	{
		return QuestionEvent{.request = readQuestionRequest(fields.child("request"_L1))};
	}
	if(type == "question_resolved"_L1)
	{
		return QuestionResolvedEvent{.callId = fields.string("call_id"_L1)};
	}
	if(type == "queue"_L1)
	{
		return QueueEvent{.messages = readMessages(fields, "messages"_L1)};
	}
	if(type == "error"_L1)
	{
		return ErrorEvent{.text = fields.string("text"_L1)};
	}
	if(type == "compaction_stream"_L1)
	{
		return CompactionStreamEvent{.reset = fields.booleanOr("reset"_L1, false),
		                             .textDelta = fields.optionalString("text_delta"_L1).value_or(QString()),
		                             .reasoningDelta = fields.optionalString("reasoning_delta"_L1).value_or(QString()),
		                             .model = fields.optionalString("model"_L1),
		                             .note = fields.optionalString("note"_L1),
		                             .done = fields.booleanOr("done"_L1, false)};
	}
	if(type == "closed"_L1)
	{
		return ClosedEvent{};
	}
	failUnknown(fields.childPath("type"_L1), u"unknown event type \"%1\""_s.arg(type));
}

ToastFrame readToast(const Fields& fields)
{
	static constexpr std::array<std::pair<QLatin1StringView, ToastFrame::Level>, 3> names{{
		{"info"_L1, ToastFrame::Level::Info},
		{"warn"_L1, ToastFrame::Level::Warn},
		{"error"_L1, ToastFrame::Level::Error},
	}};
	const ToastFrame::Level level = readEnum(fields.childPath("level"_L1), fields.string("level"_L1), names);
	return {.level = level, .text = fields.string("text"_L1)};
}

NotifyFrame readNotify(const Fields& fields)
{
	const QString kind = fields.string("notify_kind"_L1);
	NotifyFrame notify{.sessionId = fields.string("session_id"_L1),
	                   .sessionTitle = fields.string("session_title"_L1),
	                   .detail = fields.optionalString("detail"_L1)};
	const std::optional<NotifyFrame::Kind> known = notifyKindFromName(kind);
	if(!known)
	{
		failUnknown(fields.childPath("notify_kind"_L1), u"unknown notification kind \"%1\""_s.arg(kind));
	}
	notify.kind = *known;
	return notify;
}

QList<SessionInfo> readSessions(const Fields& fields)
{
	return fields.list<SessionInfo>("sessions"_L1, readSessionInfo);
}

HistoryChange readHistoryChange(const Fields& fields)
{
	const QString kind = fields.string("kind"_L1);
	if(kind == "upserted"_L1)
	{
		return HistoryChange{.kind = HistoryChange::Kind::Upserted, .session = readSessionInfo(fields.child("session"_L1))};
	}
	if(kind == "deleted"_L1)
	{
		return HistoryChange{.kind = HistoryChange::Kind::Deleted, .sessionId = fields.string("session_id"_L1)};
	}
	if(kind == "pinned"_L1)
	{
		return HistoryChange{.kind = HistoryChange::Kind::Pinned, .session = readSessionInfo(fields.child("session"_L1))};
	}
	if(kind == "reload"_L1)
	{
		return HistoryChange{.kind = HistoryChange::Kind::Reload};
	}
	failUnknown(fields.childPath("kind"_L1), u"unknown history change kind \"%1\""_s.arg(kind));
}

std::optional<quint64> readOptionalUnsigned(const Fields& fields, QLatin1StringView key)
{
	const std::optional<qint64> raw = fields.optionalInteger(key);
	if(!raw)
	{
		return std::nullopt;
	}
	if(*raw < 0)
	{
		fail(fields.childPath(key), u"expected a non-negative integer"_s);
	}
	return static_cast<quint64>(*raw);
}

std::optional<quint32> readOptionalU32(const Fields& fields, QLatin1StringView key)
{
	const std::optional<quint64> raw = readOptionalUnsigned(fields, key);
	if(!raw)
	{
		return std::nullopt;
	}
	return static_cast<quint32>(std::min<quint64>(*raw, std::numeric_limits<quint32>::max()));
}

UpdateStatusInfo readUpdateStatusInfo(const Fields& fields)
{
	return {.currentVersion = fields.string("current_version"_L1),
	        .isReleaseBuild = fields.booleanOr("is_release_build"_L1, false),
	        .releaseTarget = fields.optionalString("release_target"_L1),
	        .latestVersion = fields.optionalString("latest_version"_L1),
	        .latestTag = fields.optionalString("latest_tag"_L1),
	        .latestUrl = fields.optionalString("latest_url"_L1),
	        .latestPrerelease = fields.booleanOr("latest_prerelease"_L1, false),
	        .hasUpdate = fields.booleanOr("has_update"_L1, false),
	        .canApplyUpdate = fields.booleanOr("can_apply_update"_L1, false),
	        .cannotApplyReason = fields.optionalString("cannot_apply_reason"_L1),
	        .phase = fields.optionalString("phase"_L1).value_or(u"idle"_s),
	        .downloadedBytes = readOptionalUnsigned(fields, "downloaded_bytes"_L1).value_or(0),
	        .totalBytes = readOptionalUnsigned(fields, "total_bytes"_L1),
	        .error = fields.optionalString("error"_L1),
	        .checkedAt = fields.optionalInteger("checked_at"_L1),
	        .justUpdatedFrom = fields.optionalString("just_updated_from"_L1)};
}

ReleaseSummary readReleaseSummary(const Fields& fields)
{
	return {.tag = fields.string("tag"_L1),
	        .name = fields.optionalString("name"_L1).value_or(QString()),
	        .body = fields.optionalString("body"_L1).value_or(QString()),
	        .publishedAt = fields.optionalString("published_at"_L1).value_or(QString()),
	        .htmlUrl = fields.optionalString("html_url"_L1).value_or(QString()),
	        .prerelease = fields.booleanOr("prerelease"_L1, false),
	        .isCurrent = fields.booleanOr("is_current"_L1, false),
	        .hasMatchingAsset = fields.booleanOr("has_matching_asset"_L1, false)};
}

ReleaseListPage readReleaseListPage(const Fields& fields)
{
	return ReleaseListPage{.releases = fields.listOrEmpty<ReleaseSummary>("releases"_L1, readReleaseSummary),
	                       .page = readOptionalU32(fields, "page"_L1).value_or(1),
	                       .nextPage = readOptionalU32(fields, "next_page"_L1),
	                       .hasMore = fields.booleanOr("has_more"_L1, false),
	                       .includePrerelease = fields.booleanOr("include_prerelease"_L1, false)};
}

RestoreCandidate readRestoreCandidate(const Fields& fields)
{
	return {.info = readSessionInfo(fields.child("info"_L1)), .interrupted = fields.boolean("interrupted"_L1)};
}

std::optional<RestoreOffer> readRestoreOffer(const Fields& fields, QLatin1StringView key)
{
	const std::optional<Fields> offer = fields.optionalChild(key);
	if(!offer)
	{
		return std::nullopt;
	}
	return RestoreOffer{.sessions = offer->list<RestoreCandidate>("sessions"_L1, readRestoreCandidate),
	                    .viewed = offer->optionalString("viewed"_L1)};
}

QStringList readStrings(const Fields& fields, QLatin1StringView key)
{
	QStringList strings;
	const QJsonArray array = fields.arrayOrEmpty(key);
	for(qsizetype i = 0; i < array.size(); ++i)
	{
		if(!array.at(i).isString())
		{
			fail(fields.childPath(key) + u"[%1]"_s.arg(i), u"expected a string"_s);
		}
		strings.append(array.at(i).toString());
	}
	return strings;
}

RestoreFailure readRestoreFailure(const Fields& fields)
{
	return {.sessionId = fields.string("session_id"_L1),
	        .name = fields.string("name"_L1),
	        .error = fields.string("error"_L1)};
}

ServerFrame readServerFrame(const Fields& fields)
{
	const QString kind = fields.string("kind"_L1);
	if(kind == "response"_L1)
	{
		ResponseFrame response{.id = fields.unsignedInteger("id"_L1), .ok = fields.booleanOr("ok"_L1, false)};
		response.result = fields.optionalObject("result"_L1).value_or(QJsonObject());
		response.error = fields.optionalString("error"_L1).value_or(QString());
		response.code = fields.optionalString("code"_L1).value_or(QString());
		if(!response.ok && response.error.isEmpty())
		{
			response.error = fields.value("ok"_L1).isNull() ? ResponseWithoutOk : ResponseWithoutReason;
		}
		return response;
	}
	if(kind == "event"_L1)
	{
		return EventFrame{.sessionId = fields.string("session_id"_L1), .event = readSessionEvent(fields.child("event"_L1))};
	}
	if(kind == "sessions"_L1)
	{
		return SessionsFrame{.sessions = readSessions(fields)};
	}
	if(kind == "toast"_L1)
	{
		return readToast(fields);
	}
	if(kind == "notify"_L1)
	{
		return readNotify(fields);
	}
	if(kind == "config_changed"_L1)
	{
		return ConfigChangedFrame{.warnings = readStrings(fields, "warnings"_L1)};
	}
	if(kind == "groups_changed"_L1)
	{
		return GroupsChangedFrame{.groups = fields.listOrEmpty<StashGroup>("groups"_L1, readStashGroup)};
	}
	if(kind == "history_changed"_L1)
	{
		HistoryChangedFrame out;
		if(const std::optional<Fields> change = fields.optionalChild("change"_L1))
		{
			out.change = readHistoryChange(*change);
		}
		if(const std::optional<qint64> totalRaw = fields.optionalInteger("total"_L1))
		{
			if(*totalRaw < 0)
			{
				fail(fields.childPath("total"_L1), u"expected a non-negative integer"_s);
			}
			out.total = static_cast<int>(std::min<qint64>(*totalRaw, static_cast<qint64>(std::numeric_limits<int>::max())));
		}
		return out;
	}
	if(kind == "update_status"_L1)
	{
		return UpdateStatusFrame{.status = readUpdateStatusInfo(fields.child("status"_L1))};
	}
	if(kind == "update_applying"_L1)
	{
		return UpdateApplyingFrame{.fromVersion = fields.string("from_version"_L1),
		                           .toVersion = fields.string("to_version"_L1),
		                           .relaunch = fields.booleanOr("relaunch"_L1, false)};
	}
	if(kind == "restore_offer"_L1)
	{
		return RestoreOfferFrame{.offer = readRestoreOffer(fields, "offer"_L1),
		                         .restoredIds = readStrings(fields, "restored_ids"_L1)};
	}
	failUnknown(fields.childPath("kind"_L1), u"unknown frame kind \"%1\""_s.arg(kind));
}
SessionSnapshot readSnapshot(const Fields& fields)
{
	return {.info = readSessionInfo(fields.child("info"_L1)),
	        .messages = readMessages(fields, "messages"_L1),
	        .moreBefore = fields.booleanOr("more_before"_L1, false),
	        .totalMessages = fields.unsignedOr("total_messages"_L1, 0),
	        .startSeq = fields.unsignedOr("start_seq"_L1, 0),
	        .layoutMetas = fields.listOrEmpty<MessageLayoutMeta>("layout_metas"_L1, readMessageLayoutMeta),
	        .pendingPermissions = fields.listOrEmpty<PermissionRequest>("pending_permissions"_L1, readPermissionRequest),
	        .pendingQuestions = fields.listOrEmpty<QuestionRequest>("pending_questions"_L1, readQuestionRequest),
	        .queued = fields.listOrEmpty<Message>("queued"_L1, readMessage),
	        .lastCompactionSeq = readOptionalSeq(fields, "last_compaction_seq"_L1)};
}

} // namespace
} // namespace json

Parsed<ServerFrame> parseServerFrame(const QJsonObject& frame)
{
	return json::guarded([&] { return json::readServerFrame(json::Fields(frame, u"frame"_s)); });
}

Parsed<SessionEvent> parseSessionEvent(const QJsonObject& event)
{
	return json::guarded([&] { return json::readSessionEvent(json::Fields(event, u"event"_s)); });
}

Parsed<Delta> parseDelta(const QJsonObject& delta)
{
	return json::guarded([&] { return json::readDelta(json::Fields(delta, u"delta"_s)); });
}

Parsed<HelloResult> parseHelloResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields(result, u"hello"_s);
		return HelloResult{.serverVersion = fields.string("server_version"_L1),
		                   .protocol = static_cast<int>(fields.integerOr("protocol"_L1, 1)),
		                   .readonly = fields.booleanOr("readonly"_L1, false),
		                   .restoreOffer = json::readRestoreOffer(fields, "restore_offer"_L1)};
	});
}

Parsed<SessionInfo> parseSessionResult(const QJsonObject& result)
{
	return json::guarded([&] { return json::readSessionInfo(json::resultFields(result).child("session"_L1)); });
}

Parsed<SessionSnapshot> parseAttachResult(const QJsonObject& result)
{
	return json::guarded([&] { return json::readSnapshot(json::resultFields(result).child("snapshot"_L1)); });
}

Parsed<QList<SessionInfo>> parseSessionsResult(const QJsonObject& result)
{
	return json::guarded([&] { return json::readSessions(json::resultFields(result)); });
}

Parsed<HistoryPage> parseHistoryResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		QList<SessionInfo> sessions = json::readSessions(fields);
		const quint64 fallback = static_cast<quint64>(sessions.size());
		const quint64 totalRaw = fields.unsignedOr("total"_L1, fallback);
		const int total = static_cast<int>(std::min<quint64>(totalRaw, static_cast<quint64>(std::numeric_limits<int>::max())));
		return HistoryPage{.sessions = std::move(sessions), .total = total};
	});
}

Parsed<ResolveSessionsResult> parseResolveSessionsResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		const QJsonObject resolvedObj = fields.object("resolved"_L1);
		ResolveSessionsResult out;
		out.resolved.reserve(resolvedObj.size());
		for(auto it = resolvedObj.constBegin(); it != resolvedObj.constEnd(); ++it)
		{
			const QJsonValue& value = it.value();
			if(value.isString())
			{
				out.resolved.insert(it.key(), value.toString());
			}
			else if(value.isNull())
			{
				out.resolved.insert(it.key(), std::nullopt);
			}
			else
			{
				json::fail(fields.childPath("resolved"_L1) + u'.' + it.key(), u"expected a string or null"_s);
			}
		}
		return out;
	});
}

Parsed<PromptResult> parsePromptResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		return PromptResult{.queued = fields.booleanOr("queued"_L1, false), .messageId = fields.string("message_id"_L1)};
	});
}

Parsed<MessagesPage> parseMessagesResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		return MessagesPage{.messages = json::readMessages(fields, "messages"_L1),
		                    .moreBefore = fields.booleanOr("more_before"_L1, false),
		                    .startSeq = fields.unsignedOr("start_seq"_L1, 0),
		                    .endSeq = fields.unsignedOr("end_seq"_L1, 0)};
	});
}
Parsed<RemovedPrompt> parseRemovedPromptResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		return RemovedPrompt{.removed = fields.booleanOr("removed"_L1, false),
		                     .text = fields.optionalString("text"_L1).value_or(QString()),
		                     .images = fields.listOrEmpty<NamedImage>("images"_L1, json::readNamedImage)};
	});
}

Parsed<RemovedPrompt> parseUndoResult(const QJsonObject& result)
{
	auto parsed = parseRemovedPromptResult(result);
	if(parsed)
	{
		parsed->removed = true; // Undo answers only for what it removed
	}
	return parsed;
}

Parsed<QStringList> parseFilesResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		QStringList files;
		for(const QJsonValue& file : fields.array("files"_L1))
		{
			if(!file.isString())
			{
				json::fail(fields.childPath("files"_L1), u"expected a list of strings"_s);
			}
			files.append(file.toString());
		}
		return files;
	});
}

Parsed<QList<NamedImage>> parseNamedImages(const QJsonValue& images)
{
	return json::guarded([&] { return json::resultFields(QJsonObject{{u"images"_s, images}}).listOrEmpty<NamedImage>("images"_L1, json::readNamedImage); });
}

Parsed<ImageData> parseImageResult(const QJsonObject& result)
{
	return json::guarded([&] { return json::readImageData(json::resultFields(result).child("image"_L1)); });
}

Parsed<GoalFileContent> parseGoalFileResult(const QJsonObject& result)
{
	return json::guarded([&]() -> GoalFileContent {
		const json::Fields file = json::resultFields(result).child("file"_L1);
		const QString type = file.string("type"_L1);
		if(type == "text"_L1)
		{
			return GoalFileText{.path = file.string("path"_L1),
			                    .bytes = file.unsignedInteger("bytes"_L1),
			                    .text = file.string("text"_L1)};
		}
		if(type == "image"_L1)
		{
			return GoalFileImage{.path = file.string("path"_L1),
			                     .bytes = file.unsignedInteger("bytes"_L1),
			                     .image = json::readImageData(file.child("image"_L1))};
		}
		json::failUnknown(file.childPath("type"_L1), u"unknown goal file type \"%1\""_s.arg(type));
	});
}

Parsed<RetryNowResult> parseRetryNowResult(const QJsonObject& result)
{
	return json::guarded([&] {
		return RetryNowResult{.retried = json::resultFields(result).booleanOr("retried"_L1, false)};
	});
}

Parsed<RunToolNowResult> parseRunToolNowResult(const QJsonObject& result)
{
	return json::guarded([&] {
		return RunToolNowResult{.ran = json::resultFields(result).booleanOr("ran"_L1, false)};
	});
}

Parsed<QList<StashGroup>> parseGroupsResult(const QJsonObject& result)
{
	return json::guarded([&] {
		return json::resultFields(result).listOrEmpty<StashGroup>("groups"_L1, json::readStashGroup);
	});
}

Parsed<StashGroupResult> parseStashAllResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		StashGroupResult out;
		if(const std::optional<json::Fields> group = fields.optionalChild("group"_L1))
		{
			out.group = json::readStashGroup(*group);
		}
		out.groups = fields.listOrEmpty<StashGroup>("groups"_L1, json::readStashGroup);
		return out;
	});
}

Parsed<StashGroupResult> parseCreateGroupResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		return StashGroupResult{.group = json::readStashGroup(fields.child("group"_L1)),
		                        .groups = fields.listOrEmpty<StashGroup>("groups"_L1, json::readStashGroup)};
	});
}

Parsed<RestoreGroupResult> parseRestoreGroupResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		QStringList restoredIds;
		const QJsonArray array = fields.arrayOrEmpty("restored_ids"_L1);
		for(qsizetype i = 0; i < array.size(); ++i)
		{
			if(!array.at(i).isString())
			{
				json::fail(fields.childPath("restored_ids"_L1) + u"[%1]"_s.arg(i), u"expected a string"_s);
			}
			restoredIds.append(array.at(i).toString());
		}
		return RestoreGroupResult{.restoredIds = std::move(restoredIds),
		                          .groups = fields.listOrEmpty<StashGroup>("groups"_L1, json::readStashGroup)};
	});
}

Parsed<RestoreGroupMemberResult> parseRestoreGroupMemberResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		return RestoreGroupMemberResult{.restored = fields.booleanOr("restored"_L1, false),
		                                .groups = fields.listOrEmpty<StashGroup>("groups"_L1, json::readStashGroup)};
	});
}

Parsed<RestoreAnswer> parseRestoreAnswerResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		return RestoreAnswer{.restoredIds = json::readStrings(fields, "restored_ids"_L1),
		                     .failed = fields.listOrEmpty<RestoreFailure>("failed"_L1, json::readRestoreFailure)};
	});
}

Parsed<UpdateStatusInfo> parseUpdateStatusResult(const QJsonObject& result)
{
	return json::guarded([&] { return json::readUpdateStatusInfo(json::resultFields(result).child("status"_L1)); });
}

Parsed<CheckUpdateResult> parseCheckUpdateResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		CheckUpdateResult out{.status = json::readUpdateStatusInfo(fields.child("status"_L1))};
		if(const std::optional<json::Fields> catalog = fields.optionalChild("catalog"_L1))
		{
			out.catalog = json::readReleaseListPage(*catalog);
		}
		return out;
	});
}

Parsed<ReleaseListPage> parseReleaseListResult(const QJsonObject& result)
{
	return json::guarded([&] { return json::readReleaseListPage(json::resultFields(result)); });
}

Parsed<ReleaseSummary> parseReleaseSummaryResult(const QJsonValue& result)
{
	return json::guarded([&] {
		if(!result.isObject())
		{
			json::fail(u"result"_s, u"expected an object"_s);
		}
		return json::readReleaseSummary(json::Fields(result.toObject(), u"result"_s));
	});
}

} // namespace refgui::proto
