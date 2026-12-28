#include "proto/parse.h"
#include "proto/parse_internal.h"

#include "proto/config_jsonc.h"

#include <QJsonDocument>
#include <QSet>
#include <algorithm>
#include <limits>
#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::proto
{
namespace json
{
namespace
{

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

AgentInfo readAgent(const Fields& fields)
{
	AgentInfo agent{.name = fields.string("name"_L1), .description = fields.string("description"_L1)};
	if(const std::optional<Fields> model = fields.optionalChild("model"_L1))
	{
		agent.model = readModelRef(*model);
	}
	agent.creatable = fields.booleanOr("creatable"_L1, false);
	agent.canSpawn = fields.booleanOr("can_spawn"_L1, false);
	agent.color = fields.optionalString("color"_L1);
	return agent;
}

ModelInfo readModelInfo(const Fields& fields)
{
	return {.provider = fields.string("provider"_L1),
	        .providerName = fields.string("provider_name"_L1),
	        .id = fields.string("id"_L1),
	        .name = fields.string("name"_L1),
	        .context = fields.unsignedOr("context"_L1, 0),
	        .output = fields.unsignedOr("output"_L1, 0),
	        .images = fields.booleanOr("images"_L1, false),
	        .reasoning = fields.booleanOr("reasoning"_L1, false),
	        .variants = readStrings(fields, "variants"_L1)};
}

CommandInfo readCommand(const Fields& fields)
{
	return {.name = fields.string("name"_L1), .description = fields.string("description"_L1), .source = fields.string("source"_L1)};
}

McpServerStatus readMcpServer(const Fields& fields)
{
	return {.name = fields.string("name"_L1),
	        .status = fields.string("status"_L1),
	        .error = fields.optionalString("error"_L1),
	        .tools = readStrings(fields, "tools"_L1)};
}

// The status lines are [name, text] pairs.
QList<QPair<QString, QString>> readMcpLines(const Fields& fields)
{
	QList<QPair<QString, QString>> lines;
	const QJsonArray array = fields.arrayOrEmpty("mcp"_L1);
	for(qsizetype i = 0; i < array.size(); ++i)
	{
		const QJsonArray pair = array.at(i).toArray();
		const QString path = fields.childPath("mcp"_L1) + u"[%1]"_s.arg(i);
		if(pair.size() != 2 || !pair.at(0).isString() || !pair.at(1).isString())
		{
			fail(path, u"expected [name, text]"_s);
		}
		lines.append({pair.at(0).toString(), pair.at(1).toString()});
	}
	return lines;
}

ServerConfig readServerConfig(const Fields& fields)
{
	return {.agents = fields.list<AgentInfo>("agents"_L1, readAgent),
	        .defaultAgent = fields.string("default_agent"_L1),
	        .models = fields.list<ModelInfo>("models"_L1, readModelInfo),
	        .commands = fields.listOrEmpty<CommandInfo>("commands"_L1, readCommand),
	        .mcp = readMcpLines(fields),
	        .tui = fields.value("tui"_L1),
	        .warnings = readStrings(fields, "warnings"_L1)};
}

ConfigSubscription readConfigSubscription(const Fields& fields)
{
	const qint64 rawInterval = fields.integerOr("interval_minutes"_L1, DefaultSubscriptionIntervalMinutes);
	if(rawInterval < 0)
	{
		fail(fields.childPath("interval_minutes"_L1), u"expected a non-negative integer"_s);
	}
	const int intervalMinutes = static_cast<int>(std::min<qint64>(rawInterval, std::numeric_limits<int>::max()));
	return {.name = fields.optionalString("name"_L1),
	        .url = fields.string("url"_L1),
	        .autoUpdate = fields.booleanOr("auto_update"_L1, false),
	        .intervalMinutes = intervalMinutes,
	        .updateOnStartup = fields.booleanOr("update_on_startup"_L1, false),
	        .lastCheckedAt = fields.optionalInteger("last_checked_at"_L1),
	        .lastUpdatedAt = fields.optionalInteger("last_updated_at"_L1),
	        .lastError = fields.optionalString("last_error"_L1)};
}

ConfigFileEntry readConfigFileEntry(const Fields& fields)
{
	std::optional<ConfigSubscription> subscription;
	if(const std::optional<Fields> subFields = fields.optionalChild("subscription"_L1))
	{
		subscription = readConfigSubscription(*subFields);
	}
	return {.file = fields.string("file"_L1),
	        .active = fields.boolean("active"_L1),
	        .exists = fields.boolean("exists"_L1),
	        .label = fields.optionalString("label"_L1),
	        .summary = fields.string("summary"_L1),
	        .modifiedAt = fields.integer("modified_at"_L1),
	        .size = fields.unsignedInteger("size"_L1),
	        .isExternal = fields.booleanOr("is_external"_L1, false),
	        .subscription = std::move(subscription)};
}

QMap<QString, bool> readEnvStatus(const Fields& fields)
{
	QMap<QString, bool> status;
	const QJsonObject obj = fields.object("env_status"_L1);
	const QString basePath = fields.childPath("env_status"_L1);
	for(auto it = obj.begin(); it != obj.end(); ++it)
	{
		if(!it.value().isBool())
		{
			fail(basePath + u'.' + it.key(), u"expected a boolean"_s);
		}
		status.insert(it.key(), it.value().toBool());
	}
	return status;
}

QString requiredToken(const Fields& fields, QLatin1StringView key)
{
	const QString token = fields.string(key);
	if(token.trimmed().isEmpty())
	{
		fail(fields.childPath(key), u"empty token"_s);
	}
	return token;
}

ConfigChange readConfigChange(const Fields& fields)
{
	const auto id = fields.optionalString("id"_L1);
	const QString kind = fields.string("kind"_L1);
	if(kind != "set"_L1 && kind != "added"_L1 && kind != "removed"_L1)
	{
		fail(fields.childPath("kind"_L1), u"invalid change kind"_s);
	}
	// A saved deletion may have a redacted dynamic path. It is addressable only by ID.
	if(fields.array("path"_L1).isEmpty() && (!id || kind != "removed"_L1))
	{
		fail(fields.childPath("path"_L1), u"missing change path"_s);
	}
	return {id, readStrings(fields, "path"_L1), kind, fields.boolean("blocked"_L1)};
}

QList<ConfigChange> readChanges(const Fields& fields, bool saved, QSet<QString> ids = {})
{
	const auto changes = fields.list<ConfigChange>("changes"_L1, readConfigChange);
	for(const auto& change : changes)
	{
		if((saved && !change.id) || (change.id && (change.id->trimmed().isEmpty() || ids.contains(*change.id))))
		{
			fail(fields.childPath("changes"_L1), u"invalid change ID"_s);
		}
		if(change.id)
		{
			ids.insert(*change.id);
		}
	}
	return changes;
}

SubscriptionEdits readSubscriptionEdits(const Fields& fields)
{
	const QString status = fields.string("status"_L1);
	if(status != "ready"_L1 && status != "conflict"_L1 && status != "trust_required"_L1
	   && status != "baseline_missing"_L1 && status != "drift"_L1 && status != "damaged"_L1)
	{
		fail(fields.childPath("status"_L1), u"invalid edit status"_s);
	}
	return {requiredToken(fields, "revision"_L1), status, readChanges(fields, true)};
}

ConfigResetPreview readConfigResetPreview(const Fields& fields)
{
	const auto raw = fields.string("raw_text"_L1);
	const auto clean = jsonc::stripJsoncComments(raw);
	if(!clean || !QJsonDocument::fromJson(jsonc::stripTrailingCommas(*clean).toUtf8()).isObject())
	{
		fail(fields.childPath("raw_text"_L1), u"expected a JSONC object"_s);
	}
	fields.array("release_ids"_L1);
	const auto released = readStrings(fields, "release_ids"_L1);
	QSet<QString> ids;
	for(const auto& id : released)
	{
		if(id.trimmed().isEmpty() || ids.contains(id))
		{
			fail(fields.childPath("release_ids"_L1), u"invalid release ID"_s);
		}
		ids.insert(id);
	}
	return {requiredToken(fields, "file"_L1), requiredToken(fields, "revision"_L1), raw, released,
	        readChanges(fields, false, std::move(ids))};
}

ConfigFilesInfo readConfigFilesInfo(const Fields& fields)
{
	auto files = fields.list<ConfigFileEntry>("files"_L1, readConfigFileEntry);
	const auto selected = fields.string("selected_file"_L1);
	std::optional<SubscriptionEdits> edits;
	if(const auto child = fields.optionalChild("subscription_edits"_L1))
	{
		if(std::none_of(files.cbegin(), files.cend(), [&](const auto& entry) {
			return entry.file == selected && entry.subscription.has_value();
		}))
		{
			fail(fields.childPath("subscription_edits"_L1), u"expected a selected subscription"_s);
		}
		edits = readSubscriptionEdits(*child);
	}
	return {.configDir = fields.string("config_dir"_L1),
	        .files = std::move(files),
	        .selectedFile = selected,
	        .rawText = fields.string("raw_text"_L1),
	        .parsed = fields.value("parsed"_L1),
	        .parseError = fields.optionalString("parse_error"_L1),
	        .envStatus = readEnvStatus(fields),
	        .hasJsoncOverride = fields.boolean("has_jsonc_override"_L1),
	        .envConfigOverride = fields.optionalString("env_config_override"_L1),
	        .projectOverrides = readStrings(fields, "project_overrides"_L1),
	        .warnings = readStrings(fields, "warnings"_L1),
	        .subscriptionEdits = std::move(edits)};
}

ShellCompletionItem readShellCompletionItem(const Fields& fields)
{
	return {.value = fields.string("value"_L1),
	        .description = fields.optionalString("description"_L1).value_or(QString())};
}

} // namespace
} // namespace json

Parsed<ServerConfig> parseConfigResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		return json::readServerConfig(fields.child("config"_L1));
	});
}

Parsed<ReloadConfigResult> parseReloadConfigResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		return ReloadConfigResult{.config = json::readServerConfig(fields.child("config"_L1)),
		                          .warnings = json::readStrings(fields, "warnings"_L1)};
	});
}

Parsed<ConfigResetPreview> parseConfigResetPreviewResult(const QJsonObject& result)
{
	return json::guarded([&] { return json::readConfigResetPreview(json::resultFields(result)); });
}

Parsed<ConfigFilesInfo> parseConfigFilesResult(const QJsonObject& result)
{
	return json::guarded([&] { return json::readConfigFilesInfo(json::resultFields(result)); });
}

Parsed<QList<McpServerStatus>> parseMcpResult(const QJsonObject& result)
{
	return json::guarded([&] { return json::resultFields(result).list<McpServerStatus>("servers"_L1, json::readMcpServer); });
}

Parsed<DirListing> parseDirsResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		return DirListing{.path = fields.string("path"_L1),
		                  .dirs = json::readStrings(fields, "dirs"_L1),
		                  .files = json::readStrings(fields, "files"_L1)};
	});
}

Parsed<QStringList> parseBinariesResult(const QJsonObject& result)
{
	return json::guarded([&] {
		const json::Fields fields = json::resultFields(result);
		QStringList binaries;
		const QJsonArray array = fields.array("binaries"_L1);
		for(qsizetype i = 0; i < array.size(); ++i)
		{
			if(!array.at(i).isString())
			{
				json::fail(fields.childPath("binaries"_L1) + u"[%1]"_s.arg(i), u"expected a string"_s);
			}
			binaries.append(array.at(i).toString());
		}
		return binaries;
	});
}

Parsed<QList<ShellCompletionItem>> parseShellCompletionResult(const QJsonObject& result)
{
	return json::guarded([&] {
		return json::resultFields(result).list<ShellCompletionItem>("items"_L1, json::readShellCompletionItem);
	});
}

Parsed<QString> parseTextResult(const QJsonObject& result)
{
	return json::guarded([&] { return json::resultFields(result).string("text"_L1); });
}

Parsed<QString> parsePathResult(const QJsonObject& result)
{
	return json::guarded([&] { return json::resultFields(result).string("path"_L1); });
}

} // namespace refgui::proto
