#include "workspace/config_editor_controller.h"

#include "workspace/toast_text.h"

#include <QJsonValue>
#include <QPointer>
#include <QSet>
#include <QSignalBlocker>
#include <QUrl>
#include <algorithm>
#include <cmath>
#include <limits>

using namespace Qt::StringLiterals;

namespace refgui::workspace
{
namespace
{

constexpr double MaxSafeJsIntegerDouble = 9007199254740991.0;

OrderedJsonValue variantToOrderedJson(const QVariant& value)
{
	if(!value.isValid() || value.metaType().id() == QMetaType::Nullptr)
	{
		return {};
	}
	switch(value.metaType().id())
	{
	case QMetaType::Bool:
		return OrderedJsonValue(value.toBool());
	case QMetaType::Int:
	case QMetaType::LongLong:
		return OrderedJsonValue(value.toLongLong());
	case QMetaType::UInt:
	case QMetaType::ULongLong:
	{
		const qulonglong u = value.toULongLong();
		if(u <= static_cast<qulonglong>(std::numeric_limits<qint64>::max()))
		{
			return OrderedJsonValue(static_cast<qint64>(u));
		}
		return OrderedJsonValue(static_cast<double>(u));
	}
	case QMetaType::Double:
	case QMetaType::Float:
	{
		const double d = value.toDouble();
		if(std::isfinite(d) && std::trunc(d) == d && d >= -MaxSafeJsIntegerDouble && d <= MaxSafeJsIntegerDouble)
		{
			return OrderedJsonValue(static_cast<qint64>(d));
		}
		return OrderedJsonValue(d);
	}
	case QMetaType::QString:
		return OrderedJsonValue(value.toString());
	case QMetaType::QStringList:
	{
		OrderedJsonValue::Array arr;
		const QStringList list = value.toStringList();
		arr.reserve(list.size());
		for(const QString& item : list)
		{
			arr.append(OrderedJsonValue(item));
		}
		return OrderedJsonValue(std::move(arr));
	}
	case QMetaType::QVariantMap:
	{
		OrderedJsonObject object;
		const QVariantMap map = value.toMap();
		for(auto it = map.cbegin(); it != map.cend(); ++it)
		{
			const OrderedJsonValue child = variantToOrderedJson(it.value());
			if(!child.isUndefined())
			{
				object.set(it.key(), child);
			}
		}
		return OrderedJsonValue(std::move(object));
	}
	case QMetaType::QVariantList:
	{
		OrderedJsonValue::Array array;
		const QVariantList list = value.toList();
		for(const QVariant& item : list)
		{
			const OrderedJsonValue child = variantToOrderedJson(item);
			if(!child.isUndefined())
			{
				array.append(child);
			}
		}
		return OrderedJsonValue(std::move(array));
	}
	default:
		if(value.canConvert<QJsonValue>())
		{
			return OrderedJsonValue::fromJsonValue(value.value<QJsonValue>());
		}
		return OrderedJsonValue::fromJsonValue(QJsonValue::fromVariant(value));
	}
}

QString normalizePermissionAction(const QVariant& raw)
{
	if(raw.metaType().id() == QMetaType::Bool)
	{
		return raw.toBool() ? u"allow"_s : u"deny"_s;
	}
	QString text = raw.toString().trimmed();
	if(raw.metaType().id() != QMetaType::QString || std::any_of(text.cbegin(), text.cend(), [](QChar c) { return c.unicode() > 127; }))
	{
		return {};
	}
	text = text.toLower();
	if(text == "deny"_L1 || text == "reject"_L1 || text == "no"_L1 || text == "false"_L1)
	{
		return u"deny"_s;
	}
	if(text == "ask"_L1 || text == "confirm"_L1 || text == "prompt"_L1)
	{
		return u"ask"_s;
	}
	if(text == "allow"_L1 || text == "auto"_L1 || text == "yes"_L1 || text == "true"_L1)
	{
		return u"allow"_s;
	}
	return {};
}

QVariantMap permissionRow(const QString& tool, const QString& pattern, const QString& action)
{
	return {{u"tool"_s, tool}, {u"pattern"_s, pattern}, {u"action"_s, action}};
}

// An empty pattern in the editor denotes a scalar, not an empty subject glob.
std::optional<QVariantList> permissionRows(const OrderedJsonObject& object)
{
	QVariantList rows;
	for(const auto& entry : object.entries())
	{
		if(entry.key.trimmed().isEmpty())
		{
			return std::nullopt;
		}
		if(!entry.value.isObject())
		{
			const auto action = normalizePermissionAction(entry.value.toVariant());
			if(action.isEmpty())
			{
				return std::nullopt;
			}
			rows.append(permissionRow(entry.key, {}, action));
			continue;
		}
		const auto nested = entry.value.toObject();
		if(nested.isEmpty())
		{
			return std::nullopt;
		}
		for(const auto& sub : nested.entries())
		{
			const auto action = normalizePermissionAction(sub.value.toVariant());
			if(sub.key.isEmpty() || !sub.value.isString() || action.isEmpty())
			{
				return std::nullopt;
			}
			rows.append(permissionRow(entry.key, sub.key, action));
		}
	}
	return rows;
}

std::optional<OrderedJsonObject> buildPermissionObjectFromRules(const QVariantList& rules)
{
	OrderedJsonObject out;
	QVariantList expected;
	for(const auto& item : rules)
	{
		const auto rule = item.toMap();
		const auto tool = rule.value(u"tool"_s).toString();
		const auto pattern = rule.value(u"pattern"_s).toString();
		const auto action = normalizePermissionAction(rule.value(u"action"_s));
		if(tool.trimmed().isEmpty() || action.isEmpty() || (!pattern.isEmpty() && rule.value(u"action"_s).metaType().id() == QMetaType::Bool))
		{
			return std::nullopt;
		}
		expected.append(permissionRow(tool, pattern, action));
		if(pattern.isEmpty())
		{
			out.set(tool, OrderedJsonValue(action));
		}
		else
		{
			auto nested = out.value(tool).toObject();
			nested.set(pattern, OrderedJsonValue(action));
			out.set(tool, OrderedJsonValue(std::move(nested)));
		}
	}
	if(permissionRows(out) != expected)
	{
		return std::nullopt;
	}
	return out;
}

OrderedJsonObject singleKeyOptionsProvider(const QString& envToken)
{
	OrderedJsonObject options;
	options.set(u"apiKey"_s, OrderedJsonValue(envToken));
	OrderedJsonObject entry;
	entry.set(u"options"_s, OrderedJsonValue(std::move(options)));
	return entry;
}

void collectProviderModels(
	const QString& providerId,
	const OrderedJsonObject& providerObj,
	QSet<QString>& seen,
	QVariantList& options)
{
	const QString providerName = providerObj.value(u"name"_s).toString(providerId);
	const OrderedJsonObject modelsObj = providerObj.value(u"models"_s).toObject();
	for(const OrderedJsonObject::Entry& modelEntry : modelsObj.entries())
	{
		const OrderedJsonObject modelObj = modelEntry.value.toObject();
		if(modelObj.value(u"disabled"_s).toBool(false))
		{
			continue;
		}
		const QString fullRef = providerId + u'/' + modelEntry.key;
		if(fullRef.isEmpty() || seen.contains(fullRef))
		{
			continue;
		}
		seen.insert(fullRef);
		const QString displayName = modelObj.value(u"name"_s).toString();
		options.append(QVariantMap{
			{u"label"_s, fullRef},
			{u"value"_s, fullRef},
			{u"description"_s, displayName.isEmpty() ? providerName : displayName},
		});
	}
}

QVariantMap subscriptionToMap(const std::optional<proto::ConfigSubscription>& sub)
{
	if(!sub.has_value())
	{
		return {};
	}
	QVariantMap map{
		{u"name"_s, sub->name.value_or(QString())},
		{u"url"_s, sub->url},
		{u"autoUpdate"_s, sub->autoUpdate},
		{u"intervalMinutes"_s, sub->intervalMinutes},
		{u"updateOnStartup"_s, sub->updateOnStartup},
		{u"lastError"_s, sub->lastError ? ConfigEditorController::tr("Subscription refresh failed.") : QString()},
	};
	if(sub->lastCheckedAt.has_value())
	{
		map.insert(u"lastCheckedAt"_s, *sub->lastCheckedAt);
	}
	if(sub->lastUpdatedAt.has_value())
	{
		map.insert(u"lastUpdatedAt"_s, *sub->lastUpdatedAt);
	}
	return map;
}

QString validateSubscriptionInput(const QString& url, bool autoUpdate, int intervalMinutes)
{
	const QString trimmed = url.trimmed();
	if(trimmed.isEmpty())
	{
		return ConfigEditorController::tr("Subscription URL is required.");
	}
	const QUrl parsed(trimmed);
	if(!parsed.isValid() || (parsed.scheme() != "http"_L1 && parsed.scheme() != "https"_L1) || parsed.host().isEmpty())
	{
		return ConfigEditorController::tr("Enter a valid http:// or https:// URL.");
	}
	if(autoUpdate && intervalMinutes < proto::MinSubscriptionIntervalMinutes)
	{
		return ConfigEditorController::tr("Interval must be an integer of at least %1 minutes.")
			.arg(proto::MinSubscriptionIntervalMinutes);
	}
	return {};
}

proto::ConfigSubscriptionInput buildSubscriptionInput(
	const QString& url,
	const QString& name,
	bool autoUpdate,
	int intervalMinutes,
	bool updateOnStartup)
{
	const QString trimmedName = name.trimmed();
	const int effectiveInterval = intervalMinutes >= proto::MinSubscriptionIntervalMinutes
		? intervalMinutes
		: proto::DefaultSubscriptionIntervalMinutes;
	return proto::ConfigSubscriptionInput{
		.name = trimmedName.isEmpty() ? std::nullopt : std::optional<QString>(trimmedName),
		.url = url.trimmed(),
		.autoUpdate = autoUpdate,
		.intervalMinutes = effectiveInterval,
		.updateOnStartup = updateOnStartup,
	};
}

// Never infer a missing local file from an absent or ambiguous selected entry.
bool validSelection(const proto::ConfigFilesInfo& info, bool active = false, bool allowLegacyRead = false)
{
	const proto::ConfigFileEntry* selected = nullptr;
	int activeCount = 0;
	for(const auto& entry : info.files)
	{
		activeCount += entry.active;
		if(entry.file == info.selectedFile)
		{
			if(selected || entry.file.trimmed().isEmpty())
			{
				return false;
			}
			selected = &entry;
		}
	}
	if(!selected || (active && (!selected->active || activeCount != 1)))
	{
		return false;
	}
	if(!info.subscriptionEdits)
	{
		return !selected->subscription || allowLegacyRead;
	}
	QSet<QString> ids;
	for(const auto& change : info.subscriptionEdits->changes)
	{
		if(!change.id || change.id->isEmpty() || ids.contains(*change.id))
		{
			return false;
		}
		ids.insert(*change.id);
	}
	return selected->subscription && !info.subscriptionEdits->revision.isEmpty();
}

proto::ConfigSubscription stableBinding(const proto::ConfigSubscription& sub)
{
	return {.name = sub.name, .url = sub.url, .autoUpdate = sub.autoUpdate,
	        .intervalMinutes = sub.intervalMinutes, .updateOnStartup = sub.updateOnStartup};
}

bool sameBinding(const proto::ConfigSubscription& a, const proto::ConfigSubscription& b)
{
	return a.name == b.name && a.url == b.url && a.autoUpdate == b.autoUpdate
		&& a.intervalMinutes == b.intervalMinutes && a.updateOnStartup == b.updateOnStartup;
}

bool matchesSave(const proto::ConfigFilesInfo& info, const QString& file, const QString& sent,
                 const QString& baseline, const std::optional<proto::SubscriptionEdits>& prior,
                 const QStringList& released, const std::optional<proto::ConfigSubscription>& binding)
{
	if(info.selectedFile != file || !validSelection(info) || info.subscriptionEdits.has_value() != prior.has_value()
	   || info.parseError || !info.parsed.isObject() || !ConfigJsonPatcher::parseJsonc(info.rawText))
	{
		return false;
	}
	const auto selected = std::find_if(info.files.cbegin(), info.files.cend(), [&](const auto& entry) {
		return entry.file == file;
	});
	if(selected == info.files.cend() || !selected->exists || binding.has_value() != prior.has_value()
	   || selected->subscription.has_value() != binding.has_value()
	   || (binding && !sameBinding(*binding, *selected->subscription)))
	{
		return false;
	}
	if(!prior)
	{
		return released.isEmpty() && info.rawText == sent;
	}

	const auto& next = *info.subscriptionEdits;
	const bool statusOk = next.status == "ready"_L1
		|| (prior->status == "drift"_L1 && next.status == "drift"_L1)
		|| (prior->status == "baseline_missing"_L1 && next.status == "baseline_missing"_L1);
	if(!statusOk)
	{
		return false;
	}
	const bool unchanged = next.revision == prior->revision;
	// Only a structural no-op can return the old token and the old source text.
	if(unchanged && (prior->status != next.status || !released.isEmpty() || info.rawText != baseline
	                 || next.changes.size() != prior->changes.size()))
	{
		return false;
	}
	if(prior->status == "conflict"_L1 && !prior->changes.isEmpty() && released.isEmpty())
	{
		return false;
	}
	QMap<QString, proto::ConfigChange> saved;
	for(const auto& item : prior->changes)
	{
		saved.insert(*item.id, item);
	}
	for(const auto& item : next.changes)
	{
		if(item.blocked || released.contains(*item.id))
		{
			return false;
		}
		const auto old = saved.constFind(*item.id);
		if(unchanged && (old == saved.cend() || old->path != item.path || old->kind != item.kind || old->blocked))
		{
			return false;
		}
		if(old != saved.cend() && !old->path.isEmpty() && !item.path.isEmpty() && old->path != item.path)
		{
			return false;
		}
	}
	const auto draft = ConfigJsonPatcher::comparisonRoot(sent);
	const auto returned = ConfigJsonPatcher::comparisonRoot(info.rawText);
	return draft && returned && *draft == *returned;
}

QVariantMap fileEntryToMap(const proto::ConfigFileEntry& entry)
{
	const QString label = entry.label.value_or(QString());
	const QString displayLabel = label.isEmpty()
		? u"%1 — %2"_s.arg(entry.file, entry.summary)
		: u"%1 — %2 (%3)"_s.arg(label, entry.summary, entry.file);
	QVariantMap map{
		{u"file"_s, entry.file},
		{u"active"_s, entry.active},
		{u"exists"_s, entry.exists},
		{u"label"_s, label},
		{u"summary"_s, entry.summary},
		{u"modifiedAt"_s, entry.modifiedAt},
		{u"size"_s, entry.size},
		{u"displayLabel"_s, displayLabel},
		{u"isExternal"_s, entry.isExternal},
	};
	if(entry.subscription.has_value())
	{
		map.insert(u"subscription"_s, subscriptionToMap(entry.subscription));
	}
	return map;
}

// User-facing agent description: `display_description` unless blank, else `description` or `fallback`.
QString agentShownDescription(const OrderedJsonObject& agent, const QString& fallback)
{
	const QString display = agent.value(u"display_description"_s).toString();
	if(!display.trimmed().isEmpty())
	{
		return display;
	}
	return agent.value(u"description"_s).toString(fallback);
}

client::Result<ConfigJsonPatcher> validateRawJson(QStringView raw, bool subscribed)
{
	auto checked = ConfigJsonPatcher::parseJsonc(raw);
	if(!checked)
	{
		return checked;
	}
	if(subscribed)
	{
		const auto comparison = ConfigJsonPatcher::comparisonRoot(raw);
		if(!comparison)
		{
			return std::unexpected(comparison.error());
		}
	}
	return checked;
}

} // namespace

ConfigEditorController::ConfigEditorController(Connection& connection, BackendConfig& backendConfig, QObject* parent)
	: QObject(parent)
	, m_connection(connection)
	, m_backendConfig(backendConfig)
{
	m_changesTimer.setSingleShot(true);
	m_changesTimer.setInterval(120);
	connect(&m_changesTimer, &QTimer::timeout, this, [this] {
		if(m_changesDirty || m_draftEditsPending)
		{
			syncChanges();
			m_draftEditsPending = false;
			emit draftEditsChanged();
		}
	});
	connect(&m_connection, &Connection::stateChanged, this, [this] {
		const auto before = beforeInstall();
		const bool failed = m_saving && m_savePhase != SavePhase::Finishing;
		const bool uncertain = failed && m_savePhase != SavePhase::Preparing;
		m_savePhase = SavePhase::None;
		const bool busy = isBusy();
		++m_fetchSerial;
		++m_mutationEpoch;
		++m_draftSerial;
		if(m_loaded || busy)
		{
			m_errorText = editError(uncertain ? u"config_commit_unknown"_s : QString());
		}
		m_changesTimer.stop();
		m_changesDirty = false;
		m_draftEditsPending = false;
		m_loaded = false;
		m_savedBinding.reset();
		m_resetReview.reset();
		m_loading = m_saving = false;
		notifyInstalled(before, Installation::Disconnected, busy, failed);
	});
}

std::optional<QString> ConfigEditorController::optionalCwd() const
{
	const QString effective = m_cwd.isEmpty() ? m_backendConfig.cwd() : m_cwd;
	return effective.isEmpty() ? std::nullopt : std::optional<QString>(effective);
}

void ConfigEditorController::open(const QString& targetCwd)
{
	if(!writable() || m_dirty || m_saving || m_resetReview)
	{
		return;
	}
	m_loaded = false;
	++m_draftSerial;
	emit draftEditsChanged();
	m_cwd = targetCwd;
	setErrorText({});
	fetchTask(std::nullopt, true);
}

void ConfigEditorController::loadFile(const QString& fileName)
{
	if(!writable() || m_dirty || m_saving || m_resetReview)
	{
		return;
	}
	const QString target = fileName.trimmed();
	if(target.isEmpty())
	{
		return;
	}
	// Clearing an error can synchronously dispatch a write or replace the draft.
	// Don't claim a fetch serial on return from a superseded load.
	const QPointer<ConfigEditorController> self(this);
	const int epoch = m_mutationEpoch, serial = m_fetchSerial;
	const auto version = m_draftSerial;
	const auto cwd = optionalCwd();
	setErrorText({});
	if(!self || epoch != m_mutationEpoch || serial != m_fetchSerial || version != m_draftSerial
	   || cwd != optionalCwd() || !writable() || m_dirty || m_saving || m_resetReview)
	{
		return;
	}
	fetchTask(target, false);
}

void ConfigEditorController::save()
{
	if(isBusy() || (!m_dirty && (m_selectedFileExists || m_selectedFileSubscribed)))
	{
		return;
	}
	if(!canEdit() || (m_selectedFileSubscribed && !m_parseError.isEmpty()))
	{
		emit saveFailed();
		return;
	}
	saveTask();
}

ConfigEditorController::BeforeInstall ConfigEditorController::beforeInstall() const
{
	return {m_errorText, m_parseError, m_mode, m_dirty};
}

void ConfigEditorController::notifyInstalled(const BeforeInstall& before, Installation kind, bool busyChanged, bool failed)
{
	const QPointer<ConfigEditorController> self(this);
	const int epoch = m_mutationEpoch, serial = m_fetchSerial;
	const auto version = m_draftSerial;
	// Retire the old continuation first. Property invalidations have no payload:
	// even if a direct slot edits again, observers must see the live values.
	if(failed)
	{
		emit saveFailed();
	}
	if(self && busyChanged)
	{
		emit busyStateChanged();
	}
	if(self && before.parseError != m_parseError)
	{
		emit parseErrorChanged();
	}
	if(self && before.error != m_errorText)
	{
		emit errorTextChanged();
	}
	if(self && before.dirty != m_dirty)
	{
		emit dirtyChanged();
	}
	if(self)
	{
		emit draftEditsChanged();
	}
	if(!self || kind == Installation::Disconnected)
	{
		return;
	}
	if(before.mode != m_mode)
	{
		emit modeChanged();
	}
	if(kind != Installation::Discard && self)
	{
		emit filesChanged();
		if(self)
		{
			emit envStatusChanged();
		}
	}
	if(self)
	{
		emit parsedChanged();
	}
	if(self)
	{
		emit rawTextChanged();
	}
	if(self && kind == Installation::Discard && epoch == m_mutationEpoch && serial == m_fetchSerial && version == m_draftSerial)
	{
		emit draftReplaced(0, 0);
	}
}

void ConfigEditorController::discard()
{
	const auto before = beforeInstall();
	bool revoked;
	{
		const QSignalBlocker blocker(this);
		m_rawText = m_baselineRawText;
		if(m_hasValidBaseline)
		{
			m_patcher.setOrderedRoot(m_baselineRoot);
			setParseError({});
		}
		else
		{
			m_patcher.setOrderedRoot({});
			const auto reparsed = validateRawJson(m_baselineRawText, m_selectedFileSubscribed);
			setParseError(reparsed ? QString() : reparsed.error().message);
		}
		++m_revision;
		setErrorText({});
		revoked = restoreSavedEdits();
		updateDirty(false);
		if(!visualRoundTripSafe(m_rawText))
		{
			m_mode = u"json"_s;
		}
	}
	notifyInstalled(before, Installation::Discard, revoked);
}

void ConfigEditorController::createProfile(const QString& label, bool cloneCurrent, const QString& file)
{
	if(!m_loaded || !writable() || isBusy() || m_dirty)
	{
		return;
	}
	setErrorText({});
	const QString trimmedLabel = label.trimmed();
	const QString trimmedFile = file.trimmed();
	createTask(trimmedLabel.isEmpty() ? std::nullopt : std::optional<QString>(trimmedLabel),
	           cloneCurrent,
	           trimmedFile.isEmpty() ? std::nullopt : std::optional<QString>(trimmedFile),
	           std::nullopt);
}

void ConfigEditorController::createSubscriptionProfile(const QString& url,
                                                       const QString& name,
                                                       const QString& file,
                                                       bool autoUpdate,
                                                       int intervalMinutes,
                                                       bool updateOnStartup)
{
	if(!m_loaded || !writable() || isBusy() || m_dirty)
	{
		return;
	}
	const QString validationError = validateSubscriptionInput(url, autoUpdate, intervalMinutes);
	if(!validationError.isEmpty())
	{
		setErrorText(validationError);
		return;
	}
	setErrorText({});
	const QString trimmedName = name.trimmed();
	const QString trimmedFile = file.trimmed();
	createTask(trimmedName.isEmpty() ? std::nullopt : std::optional<QString>(trimmedName),
	           false,
	           trimmedFile.isEmpty() ? std::nullopt : std::optional<QString>(trimmedFile),
	           buildSubscriptionInput(url, name, autoUpdate, intervalMinutes, updateOnStartup));
}

void ConfigEditorController::saveSubscription(const QString& file,
                                              const QString& url,
                                              const QString& name,
                                              bool autoUpdate,
                                              int intervalMinutes,
                                              bool updateOnStartup)
{
	const QString trimmedFile = file.trimmed();
	if(!m_loaded || !writable() || isBusy() || m_dirty || trimmedFile.isEmpty() || trimmedFile != m_selectedFile || (m_selectedFileSubscribed && !m_edits))
	{
		return;
	}
	const QString validationError = validateSubscriptionInput(url, autoUpdate, intervalMinutes);
	if(!validationError.isEmpty())
	{
		setErrorText(validationError);
		return;
	}
	setErrorText({});
	setSubscriptionTask(trimmedFile, buildSubscriptionInput(url, name, autoUpdate, intervalMinutes, updateOnStartup));
}

void ConfigEditorController::unlinkSubscription(const QString& file)
{
	const QString trimmedFile = file.trimmed();
	if(!m_loaded || !writable() || isBusy() || m_dirty || trimmedFile.isEmpty() || trimmedFile != m_selectedFile || (m_selectedFileSubscribed && !m_edits))
	{
		return;
	}
	setErrorText({});
	setSubscriptionTask(trimmedFile, std::nullopt);
}

void ConfigEditorController::refreshSubscription(const QString& file)
{
	const QString trimmedFile = file.trimmed();
	if(!m_loaded || !writable() || isBusy() || m_dirty || trimmedFile.isEmpty() || trimmedFile != m_selectedFile || (m_selectedFileSubscribed && !m_edits))
	{
		return;
	}
	setErrorText({});
	refreshSubscriptionTask(trimmedFile);
}

void ConfigEditorController::activateProfile(const QString& fileName)
{
	if(!m_loaded || !writable() || isBusy() || m_dirty || fileName.trimmed().isEmpty())
	{
		return;
	}
	setErrorText({});
	activateTask(fileName.trimmed());
}

void ConfigEditorController::deleteProfile(const QString& fileName)
{
	const QString trimmed = fileName.trimmed();
	if(!m_loaded || !writable() || isBusy() || m_dirty || trimmed.isEmpty() || trimmed != m_selectedFile || (m_selectedFileSubscribed && !m_edits))
	{
		return;
	}
	bool wasActive = (trimmed == m_selectedFile && m_selectedFileActive);
	bool wasExternal = (trimmed == m_selectedFile && m_selectedFileExternal);
	for(const QVariant& item : std::as_const(m_files))
	{
		const QVariantMap map = item.toMap();
		if(map.value(u"file"_s).toString() == trimmed)
		{
			wasActive = map.value(u"active"_s).toBool();
			wasExternal = map.value(u"isExternal"_s).toBool();
			break;
		}
	}
	setErrorText({});
	deleteTask(trimmed, wasActive, wasExternal);
}

void ConfigEditorController::reloadFromDisk()
{
	if(!writable() || isBusy() || m_dirty)
	{
		return;
	}
	setErrorText({});
	if(!m_loaded)
	{
		fetchTask(std::nullopt, true);
		return;
	}
	reloadTask();
}

bool ConfigEditorController::safeVisualValue(const QString& raw) const
{
	return !m_selectedFileSubscribed || ConfigJsonPatcher::parseJsoncValue(raw, true).has_value();
}

bool ConfigEditorController::visualRoundTripSafe(QStringView raw) const
{
	const auto value = ConfigJsonPatcher::parseJsoncValue(raw, true);
	return value && value->isObject();
}

bool ConfigEditorController::setMode(const QString& targetMode)
{
	if(targetMode != "visual"_L1 && targetMode != "json"_L1)
	{
		return false;
	}
	if(targetMode == m_mode)
	{
		return true;
	}
	++m_draftSerial;
	clearReview();
	if(targetMode == "visual"_L1)
	{
		const auto checked = validateRawJson(m_rawText, m_selectedFileSubscribed);
		if(!checked)
		{
			setParseError(checked.error().message);
			return false;
		}
		if(!visualRoundTripSafe(m_rawText))
		{
			setErrorText(tr("Use JSON to preserve numeric precision and key order."));
			return false;
		}
		setParseError({});
		m_patcher.setOrderedRoot(checked->orderedRoot());
		++m_revision;
		m_mode = u"visual"_s;
		emit parsedChanged();
		emit modeChanged();
		return true;
	}

	m_mode = u"json"_s;
	emit modeChanged();
	return true;
}

void ConfigEditorController::setRawText(const QString& newText)
{
	if(newText == m_rawText)
	{
		return;
	}
	m_rawText = newText;
	setErrorText({});

	const auto checked = validateRawJson(m_rawText, m_selectedFileSubscribed);
	if(checked)
	{
		setParseError({});
		m_patcher.setOrderedRoot(checked->orderedRoot());
		++m_revision;
		emit parsedChanged();
	}
	else
	{
		setParseError(checked.error().message);
	}

	updateDirty(m_rawText != m_baselineRawText);
	updateChanges(true, m_mode == "json"_L1);
	emit rawTextChanged();
}

QVariant ConfigEditorController::valueAt(const QStringList& path) const
{
	const OrderedJsonValue val = m_patcher.orderedValueAt(path);
	return val.isUndefined() ? QVariant() : val.toVariant();
}

bool ConfigEditorController::boolAt(const QStringList& path, bool fallback) const
{
	const OrderedJsonValue val = m_patcher.orderedValueAt(path);
	return val.isBool() ? val.toBool() : fallback;
}

bool ConfigEditorController::contains(const QStringList& path) const
{
	return m_patcher.contains(path);
}

QStringList ConfigEditorController::keysAt(const QStringList& path) const
{
	if(path.isEmpty())
	{
		return m_patcher.orderedRoot().keys();
	}
	const OrderedJsonValue val = m_patcher.orderedValueAt(path);
	if(!val.isObject())
	{
		return {};
	}
	return val.toObject().keys();
}

QVariantList ConfigEditorController::orderedEntriesAt(const QStringList& path) const
{
	OrderedJsonObject object;
	if(path.isEmpty())
	{
		object = m_patcher.orderedRoot();
	}
	else
	{
		const OrderedJsonValue val = m_patcher.orderedValueAt(path);
		if(!val.isObject())
		{
			return {};
		}
		object = val.toObject();
	}

	QVariantList entries;
	entries.reserve(object.size());
	for(const OrderedJsonObject::Entry& entry : object.entries())
	{
		entries.append(QVariantMap{
			{u"key"_s, entry.key},
			{u"value"_s, entry.value.toVariant()},
			{u"json"_s, entry.value.toCompactJson()},
		});
	}
	return entries;
}

void ConfigEditorController::setOrderedObjectAt(
	const QStringList& path,
	const QVariantList& entries,
	bool removeWhenEmpty,
	bool pruneEmptyAncestors)
{
	if(path.isEmpty())
	{
		return;
	}
	OrderedJsonObject nextObj;
	for(const QVariant& item : entries)
	{
		const QVariantMap map = item.toMap();
		const QString key = map.value(u"key"_s).toString();
		if(!map.contains(u"key"_s) || nextObj.contains(key))
		{
			setErrorText(tr("Use JSON to preserve numeric precision and key order."));
			return;
		}
		if(map.value(u"json"_s).isValid())
		{
			if(const auto parsedVal = ConfigJsonPatcher::parseJsoncValue(map.value(u"json"_s).toString(), m_selectedFileSubscribed))
			{
				nextObj.set(key, *parsedVal);
				continue;
			}
			if(m_selectedFileSubscribed)
			{
				setErrorText(tr("Use JSON to preserve numeric precision and key order."));
				return;
			}
		}
		const OrderedJsonValue val = variantToOrderedJson(map.value(u"value"_s));
		if(val.isUndefined())
		{
			setErrorText(tr("Use JSON to preserve numeric precision and key order."));
			return;
		}
		nextObj.set(key, val);
	}

	if(removeWhenEmpty && nextObj.isEmpty())
	{
		removeAt(path, pruneEmptyAncestors);
		return;
	}
	const OrderedJsonValue nextVal(std::move(nextObj));
	if(m_patcher.orderedValueAt(path) == nextVal)
	{
		return;
	}
	m_patcher.setOrderedValueAt(path, nextVal);
	afterPatcherMutated();
}

QVariant ConfigEditorController::permissionAt(const QStringList& path) const
{
	const OrderedJsonValue val = m_patcher.orderedValueAt(path);
	if(val.isUndefined() || val.isNull())
	{
		return {};
	}
	if(val.isObject())
	{
		if(const auto rows = permissionRows(val.toObject()))
		{
			return *rows;
		}
	}
	// An invalid action disables only this projection; null/undefined mean inherit.
	return val.isString() ? normalizePermissionAction(val.toVariant()) : QString();
}

void ConfigEditorController::setPermissionAt(const QStringList& path, const QVariant& permission, bool pruneEmptyAncestors)
{
	if(path.isEmpty())
	{
		return;
	}
	if(!permission.isValid() || permission.metaType().id() == QMetaType::Nullptr)
	{
		removeAt(path, pruneEmptyAncestors);
		return;
	}
	if(permission.metaType().id() == QMetaType::QString)
	{
		const auto action = normalizePermissionAction(permission);
		if(!action.isEmpty())
		{
			setValueAt(path, action);
			return;
		}
	}
	if(permission.metaType().id() == QMetaType::QVariantList)
	{
		if(const auto built = buildPermissionObjectFromRules(permission.toList()))
		{
			if(built->isEmpty())
			{
				removeAt(path, pruneEmptyAncestors);
			}
			else if(const OrderedJsonValue value(*built); m_patcher.orderedValueAt(path) != value)
			{
				m_patcher.setOrderedValueAt(path, value);
				afterPatcherMutated();
			}
			return;
		}
	}
	setErrorText(tr("Use JSON to preserve numeric precision and key order."));
}

void ConfigEditorController::setValueAt(const QStringList& path, const QVariant& value)
{
	if(path.isEmpty())
	{
		return;
	}
	const OrderedJsonValue jsonVal = variantToOrderedJson(value);
	if(jsonVal.isUndefined())
	{
		removeAt(path);
		return;
	}
	if(m_patcher.orderedValueAt(path) == jsonVal)
	{
		return;
	}
	m_patcher.setOrderedValueAt(path, jsonVal);
	afterPatcherMutated();
}

void ConfigEditorController::setStringAt(const QStringList& path, const QString& text, bool removeWhenEmpty)
{
	if(path.isEmpty())
	{
		return;
	}
	if(removeWhenEmpty && text.isEmpty())
	{
		removeAt(path);
		return;
	}
	setValueAt(path, text);
}

void ConfigEditorController::setStringListAt(const QStringList& path, const QStringList& list, bool removeWhenEmpty)
{
	if(path.isEmpty())
	{
		return;
	}
	if(removeWhenEmpty && list.isEmpty())
	{
		removeAt(path);
		return;
	}
	OrderedJsonValue::Array arr;
	arr.reserve(list.size());
	for(const QString& item : list)
	{
		arr.append(OrderedJsonValue(item));
	}
	const OrderedJsonValue nextVal(std::move(arr));
	if(m_patcher.orderedValueAt(path) == nextVal)
	{
		return;
	}
	m_patcher.setOrderedValueAt(path, nextVal);
	afterPatcherMutated();
}

QString ConfigEditorController::setSerializedJsonAt(const QStringList& path, const QString& jsonText, bool removeWhenEmptyObject)
{
	if(path.isEmpty())
	{
		return {};
	}
	const QString trimmed = jsonText.trimmed();
	if(trimmed.isEmpty())
	{
		removeAt(path);
		return {};
	}
	const auto parsed = ConfigJsonPatcher::parseJsoncValue(trimmed, m_selectedFileSubscribed);
	if(!parsed)
	{
		return parsed.error().message;
	}
	if(removeWhenEmptyObject && parsed->isObject() && parsed->toObject().isEmpty())
	{
		removeAt(path);
		return {};
	}
	if(m_patcher.orderedValueAt(path) == *parsed)
	{
		return {};
	}
	m_patcher.setOrderedValueAt(path, *parsed);
	afterPatcherMutated();
	return {};
}

QString ConfigEditorController::formatJsonAt(const QStringList& path) const
{
	const OrderedJsonValue val = path.isEmpty()
		? OrderedJsonValue(m_patcher.orderedRoot())
		: m_patcher.orderedValueAt(path);
	if(val.isUndefined() || val.isNull())
	{
		return {};
	}
	if(val.isObject() || val.isArray())
	{
		return val.toIndentedJson();
	}
	return val.toCompactJson();
}

void ConfigEditorController::removeAt(const QStringList& path, bool pruneEmptyAncestors)
{
	if(path.isEmpty() || !m_patcher.contains(path))
	{
		return;
	}
	m_patcher.removeAt(path, pruneEmptyAncestors && !m_selectedFileSubscribed);
	afterPatcherMutated();
}

bool ConfigEditorController::renameKeyAt(const QStringList& parentPath, const QString& oldKey, const QString& newKey)
{
	const QString trimmed = newKey.trimmed();
	if(trimmed.isEmpty())
	{
		return false;
	}
	if(oldKey == trimmed)
	{
		return true;
	}
	if(!m_patcher.renameKeyAt(parentPath, oldKey, trimmed))
	{
		return false;
	}
	afterPatcherMutated();
	return true;
}

QString ConfigEditorController::uniqueKeyUnder(const QStringList& parentPath, const QString& baseName) const
{
	const QStringList existing = keysAt(parentPath);
	if(!existing.contains(baseName))
	{
		return baseName;
	}
	for(int i = 2; i < 1000; ++i)
	{
		const QString candidate = u"%1-%2"_s.arg(baseName).arg(i);
		if(!existing.contains(candidate))
		{
			return candidate;
		}
	}
	return {};
}

QString ConfigEditorController::addProviderPreset(const QString& presetId, const QString& customKey)
{
	const QStringList providerRoot{u"provider"_s};
	QString key;
	OrderedJsonObject entry;

	if(presetId == "anthropic"_L1)
	{
		key = uniqueKeyUnder(providerRoot, u"anthropic"_s);
		entry = singleKeyOptionsProvider(u"{env:ANTHROPIC_API_KEY}"_s);
	}
	else if(presetId == "openai"_L1)
	{
		key = uniqueKeyUnder(providerRoot, u"openai"_s);
		entry = singleKeyOptionsProvider(u"{env:OPENAI_API_KEY}"_s);
	}
	else if(presetId == "deepseek"_L1)
	{
		key = uniqueKeyUnder(providerRoot, u"deepseek"_s);
		entry = singleKeyOptionsProvider(u"{env:DEEPSEEK_API_KEY}"_s);
	}
	else if(presetId == "openrouter"_L1)
	{
		key = uniqueKeyUnder(providerRoot, u"openrouter"_s);
		entry = singleKeyOptionsProvider(u"{env:OPENROUTER_API_KEY}"_s);
	}
	else if(presetId == "ollama"_L1)
	{
		key = uniqueKeyUnder(providerRoot, u"ollama"_s);
		OrderedJsonObject options;
		options.set(u"baseURL"_s, OrderedJsonValue(u"http://localhost:11434/v1"_s));
		entry.set(u"name"_s, OrderedJsonValue(u"Ollama / Local"_s));
		entry.set(u"options"_s, OrderedJsonValue(std::move(options)));
		entry.set(u"models"_s, OrderedJsonValue(OrderedJsonObject{}));
	}
	else
	{
		const QString requested = customKey.trimmed();
		if(!requested.isEmpty())
		{
			if(keysAt(providerRoot).contains(requested))
			{
				return {};
			}
			key = requested;
		}
		else
		{
			key = uniqueKeyUnder(providerRoot, u"custom"_s);
		}
		OrderedJsonObject options;
		options.set(u"baseURL"_s, OrderedJsonValue(u"https://example.com/v1"_s));
		options.set(u"apiKey"_s, OrderedJsonValue(u"{env:API_KEY}"_s));
		entry.set(u"options"_s, OrderedJsonValue(std::move(options)));
		entry.set(u"models"_s, OrderedJsonValue(OrderedJsonObject{}));
	}

	if(key.isEmpty())
	{
		return {};
	}
	m_patcher.setOrderedValueAt({u"provider"_s, key}, OrderedJsonValue(std::move(entry)));
	afterPatcherMutated();
	return key;
}

QVariantList ConfigEditorController::modelOptions() const
{
	QVariantList options;
	QSet<QString> seen;

	// Models defined in the edited JSON object first (preserving provider & model key order).
	const OrderedJsonObject providers = m_patcher.orderedValueAt({u"provider"_s}).toObject();
	for(const OrderedJsonObject::Entry& providerEntry : providers.entries())
	{
		collectProviderModels(providerEntry.key, providerEntry.value.toObject(), seen, options);
	}

	// Plus models from the live BackendConfig (e.g. env-detected built-in providers).
	for(const proto::ModelInfo& model : m_backendConfig.config().models)
	{
		const QString fullRef = model.provider + u'/' + model.id;
		if(fullRef.isEmpty() || seen.contains(fullRef))
		{
			continue;
		}
		seen.insert(fullRef);
		options.append(QVariantMap{
			{u"label"_s, fullRef},
			{u"value"_s, fullRef},
			{u"description"_s, model.name},
		});
	}

	return options;
}

QVariantList ConfigEditorController::agentOptions() const
{
	QVariantList options;
	QSet<QString> seen;

	const auto appendAgent = [&](const QString& name, const QString& description) {
		if(name.isEmpty() || name == "compaction"_L1 || seen.contains(name))
		{
			return;
		}
		seen.insert(name);
		options.append(QVariantMap{
			{u"label"_s, name},
			{u"value"_s, name},
			{u"description"_s, description},
		});
	};

	const OrderedJsonObject agentsObj = m_patcher.orderedValueAt({u"agent"_s}).toObject();

	struct BuiltinDef
	{
		QString name;
		QString description;
	};
	const QList<BuiltinDef> builtins{
		{u"build"_s, tr("Default agent with full tool access")},
		{u"plan"_s, tr("Analysis and planning (Markdown .md edits only)")},
		{u"general"_s, tr("Multi-step tasks")},
		{u"explore"_s, tr("Fast read-only exploration")},
		{u"ref"_s, tr("Self-configuration assistant for ref")},
	};
	for(const BuiltinDef& builtin : builtins)
	{
		const OrderedJsonObject overrideObj = agentsObj.value(builtin.name).toObject();
		if(overrideObj.value(u"disable"_s).toBool(false) || overrideObj.value(u"disabled"_s).toBool(false))
		{
			continue;
		}
		appendAgent(builtin.name, agentShownDescription(overrideObj, builtin.description));
	}

	for(const OrderedJsonObject::Entry& entry : agentsObj.entries())
	{
		const OrderedJsonObject obj = entry.value.toObject();
		if(obj.value(u"disable"_s).toBool(false) || obj.value(u"disabled"_s).toBool(false))
		{
			continue;
		}
		appendAgent(entry.key, agentShownDescription(obj, {}));
	}

	for(const proto::AgentInfo& agent : m_backendConfig.config().agents)
	{
		appendAgent(agent.name, agent.description);
	}

	return options;
}

QVariantList ConfigEditorController::variantOptions(const QString& modelRef) const
{
	QString effectiveModel = modelRef.trimmed();
	if(effectiveModel.isEmpty())
	{
		effectiveModel = valueAt({u"model"_s}).toString().trimmed();
	}
	const qsizetype hash = effectiveModel.indexOf(u'#');
	if(hash >= 0)
	{
		effectiveModel = effectiveModel.left(hash).trimmed();
	}
	const qsizetype slash = effectiveModel.indexOf(u'/');
	if(slash <= 0 || slash + 1 >= effectiveModel.size())
	{
		return {};
	}
	const QString providerId = effectiveModel.left(slash);
	const QString modelId = effectiveModel.mid(slash + 1);

	QVariantList options;
	QSet<QString> seen;
	const auto appendVariants = [&](const QStringList& variants) {
		for(const QString& variant : variants)
		{
			if(variant.isEmpty() || seen.contains(variant))
			{
				continue;
			}
			seen.insert(variant);
			options.append(QVariantMap{
				{u"label"_s, variant},
				{u"value"_s, variant},
			});
		}
	};

	appendVariants(keysAt({u"provider"_s, providerId, u"models"_s, modelId, u"variants"_s}));
	appendVariants(m_backendConfig.variantsOf(providerId, modelId));
	return options;
}

void ConfigEditorController::applyServerInfo(const proto::ConfigFilesInfo& info, bool resetModeOnValid)
{
	const auto before = beforeInstall();
	m_loaded = false;
	m_savedBinding.reset();
	m_configDir = info.configDir;
	m_selectedFile = info.selectedFile;
	m_selectedFileActive = (info.selectedFile == "ref.json"_L1);
	m_selectedFileExists = false;
	m_selectedFileExternal = false;
	m_selectedFileSubscribed = false;
	m_selectedSubscription.clear();

	QVariantList mappedFiles;
	mappedFiles.reserve(info.files.size());
	for(const proto::ConfigFileEntry& entry : info.files)
	{
		if(entry.file == info.selectedFile)
		{
			m_selectedFileActive = entry.active;
			m_selectedFileExists = entry.exists;
			m_selectedFileExternal = entry.isExternal;
			m_selectedFileSubscribed = entry.subscription.has_value();
			m_loaded = !m_selectedFileSubscribed || info.subscriptionEdits.has_value();
			m_selectedSubscription = subscriptionToMap(entry.subscription);
			if(entry.subscription)
			{
				m_savedBinding = stableBinding(*entry.subscription);
			}
		}
		mappedFiles.append(fileEntryToMap(entry));
	}
	m_files = std::move(mappedFiles);
	m_edits = m_selectedFileSubscribed ? info.subscriptionEdits : std::nullopt;

	m_hasJsoncOverride = info.hasJsoncOverride;
	m_envConfigOverride = info.envConfigOverride.value_or(QString());
	m_projectOverrides = info.projectOverrides;
	m_warnings = info.warnings;

	QVariantMap nextEnv;
	for(auto it = info.envStatus.cbegin(); it != info.envStatus.cend(); ++it)
	{
		nextEnv.insert(it.key(), it.value());
	}
	m_envStatus = std::move(nextEnv);

	m_baselineRawText = info.rawText;
	m_rawText = info.rawText;

	const auto parsed = validateRawJson(info.rawText, m_selectedFileSubscribed);
	const bool validObject = !info.parseError && info.parsed.isObject() && (parsed || !m_selectedFileSubscribed);
	m_hasValidBaseline = validObject;
	if(validObject)
	{
		m_baselineRoot = parsed ? parsed->orderedRoot() : OrderedJsonObject::fromJsonObject(info.parsed.toObject());
		m_patcher.setOrderedRoot(m_baselineRoot);
		m_parseError.clear();
		if(!visualRoundTripSafe(info.rawText))
		{
			m_mode = u"json"_s;
		}
		else if(resetModeOnValid && m_mode != "visual"_L1)
		{
			m_mode = u"visual"_s;
		}
	}
	else
	{
		m_baselineRoot = {};
		m_patcher.setOrderedRoot({});
		m_parseError = info.parseError.value_or(!parsed ? parsed.error().message : tr("Configuration root must be a JSON object."));
		m_mode = u"json"_s;
	}

	++m_revision;
	const bool revoked = restoreSavedEdits();
	m_dirty = false;
	notifyInstalled(before, Installation::Baseline, revoked);
}

void ConfigEditorController::afterPatcherMutated()
{
	++m_revision;
	m_rawText = m_selectedFileSubscribed && m_patcher.orderedRoot() == m_baselineRoot && visualRoundTripSafe(m_baselineRawText)
		? m_baselineRawText : m_patcher.toJson();
	setParseError({});
	setErrorText({});
	updateDirty(m_selectedFileSubscribed ? m_rawText != m_baselineRawText
	                                   : !m_hasValidBaseline || m_patcher.orderedRoot() != m_baselineRoot);
	updateChanges();
	emit parsedChanged();
	emit rawTextChanged();
}

void ConfigEditorController::updateDirty(bool nextDirty)
{
	nextDirty = nextDirty || !m_releaseIds.isEmpty();
	if(m_dirty == nextDirty)
	{
		return;
	}
	m_dirty = nextDirty;
	emit dirtyChanged();
}

void ConfigEditorController::setErrorText(const QString& message)
{
	if(m_errorText == message)
	{
		return;
	}
	m_errorText = message;
	emit errorTextChanged();
}

void ConfigEditorController::setParseError(const QString& message)
{
	if(m_parseError == message)
	{
		return;
	}
	m_parseError = message;
	emit parseErrorChanged();
}

void ConfigEditorController::setLoading(bool value)
{
	if(m_loading == value)
	{
		return;
	}
	m_loading = value;
	emit busyStateChanged();
}

void ConfigEditorController::setSaving(bool value)
{
	if(m_saving == value)
	{
		return;
	}
	m_saving = value;
	emit busyStateChanged();
}

QCoro::Task<> ConfigEditorController::fetchTask(std::optional<QString> fileName, bool resetModeOnValid)
{
	const int serial = ++m_fetchSerial;
	const auto version = m_draftSerial;
	const QPointer<ConfigEditorController> self(this);
	setLoading(true);
	const auto result = co_await m_connection.backend().client().getConfigFiles(fileName, optionalCwd());
	if(!self || serial != m_fetchSerial)
	{
		co_return;
	}
	setLoading(false);
	if(!self || serial != m_fetchSerial)
	{
		co_return;
	}
	if(version != m_draftSerial || !writable())
	{
		setErrorText(editError({}));
		co_return;
	}
	if(!result)
	{
		setErrorText(editError({}));
		co_return;
	}
	if((fileName && *fileName != result->selectedFile) || !validSelection(*result, !fileName, true))
	{
		setErrorText(editError({}));
		co_return;
	}
	applyServerInfo(*result, resetModeOnValid);
}

void ConfigEditorController::reportWriteFailure(const client::Result<proto::ConfigFilesInfo>& result, bool forSave)
{
	// A missing/invalid success payload is no more conclusive than losing the connection.
	// Only an explicit server rejection can leave the current revision safe to retry.
	const auto code = !result && result.error().serverRejected ? result.error().code : u"config_commit_unknown"_s;
	const bool requiresRead = code == "config_commit_unknown"_L1 || code == "config_stale"_L1 || code == "config_unavailable"_L1;
	const bool correctable = code == "config_conflict"_L1 || code == "config_trust_required"_L1 || code == "invalid_reset"_L1;
	// A future code is still a rejection, but unlike an uncoded refusal it may invalidate the Save baseline.
	const bool unknownSaveCode = forSave && !code.isEmpty() && !requiresRead && !correctable;
	if(requiresRead || unknownSaveCode)
	{
		m_loaded = false;
		emit draftEditsChanged();
	}
	else if(!correctable)
	{
		setErrorText(tr("The server rejected the save. Check your draft and try again."));
		return;
	}
	setErrorText(editError(unknownSaveCode ? u"config_commit_unknown"_s : code));
}

QCoro::Task<> ConfigEditorController::saveTask()
{
	const QPointer<ConfigEditorController> self(this);
	const auto fileName = m_selectedFile;
	const auto raw = m_rawText;
	const auto mode = m_mode;
	const bool wasSubscribed = m_selectedFileSubscribed;
	QString content;
	if(mode == "json"_L1 || wasSubscribed)
	{
		const auto checked = validateRawJson(raw, wasSubscribed);
		if(!checked)
		{
			const auto before = beforeInstall();
			m_parseError = m_errorText = checked.error().message;
			emit saveFailed();
			if(self && before.parseError != m_parseError)
			{
				emit parseErrorChanged();
			}
			if(self && before.error != m_errorText)
			{
				emit errorTextChanged();
			}
			co_return;
		}
		m_patcher.setOrderedRoot(checked->orderedRoot());
		content = wasSubscribed || raw.endsWith(u'\n') ? raw : raw + u'\n';
	}
	else
	{
		content = m_patcher.toJson();
	}

	const int serial = ++m_fetchSerial;
	const int epoch = m_mutationEpoch;
	const auto version = m_draftSerial;
	const auto expected = expectedRevision();
	const auto prior = m_edits;
	const auto baseline = m_baselineRawText;
	const auto baselineRoot = m_baselineRoot;
	const bool validBaseline = m_hasValidBaseline;
	const auto released = m_releaseIds;
	const auto binding = m_savedBinding;
	const auto cwd = optionalCwd();
	const auto current = [this, self, epoch, serial] {
		return self && epoch == m_mutationEpoch && serial == m_fetchSerial;
	};
	const auto owns = [&] {
		return current() && m_saving && m_savePhase != SavePhase::None;
	};
	const auto sameDraft = [&] {
		if(!owns() || version != m_draftSerial || !canEdit() || m_loading || m_resetReview || !m_parseError.isEmpty()
		   || fileName != m_selectedFile || wasSubscribed != m_selectedFileSubscribed || mode != m_mode || raw != m_rawText
		   || expected != expectedRevision() || released != m_releaseIds || cwd != optionalCwd()
		   || validBaseline != m_hasValidBaseline || baseline != m_baselineRawText || baselineRoot != m_baselineRoot
		   || binding.has_value() != m_savedBinding.has_value() || (binding && !sameBinding(*binding, *m_savedBinding))
		   || prior.has_value() != m_edits.has_value())
		{
			return false;
		}
		const auto same = [](const auto& a, const auto& b) {
			return a.id == b.id && a.path == b.path && a.kind == b.kind && a.blocked == b.blocked;
		};
		return !prior || (prior->status == m_edits->status
		       && std::equal(prior->changes.cbegin(), prior->changes.cend(), m_edits->changes.cbegin(), m_edits->changes.cend(), same));
	};
	// Consume the continuation while new writes are still excluded. A reset or
	// disconnect in the signal takes ownership of clearing the busy bit.
	const auto finishFailure = [&] {
		m_savePhase = SavePhase::Finishing;
		emit saveFailed();
		if(owns() && m_savePhase == SavePhase::Finishing)
		{
			m_savePhase = SavePhase::None;
			setSaving(false);
		}
	};
	const auto abortUnsent = [&] {
		if(owns() && m_savePhase == SavePhase::Preparing)
		{
			finishFailure();
		}
	};

	const bool clearParse = !m_parseError.isEmpty();
	m_parseError.clear();
	m_savePhase = SavePhase::Preparing;
	setSaving(true);
	if(!sameDraft())
	{
		abortUnsent();
		co_return;
	}
	if(clearParse)
	{
		emit parseErrorChanged();
		if(!sameDraft())
		{
			abortUnsent();
			co_return;
		}
	}
	setErrorText({});
	if(!sameDraft())
	{
		abortUnsent();
		co_return;
	}
	m_savePhase = SavePhase::Sent;
	const auto result = co_await m_connection.backend().client().saveConfigFile(fileName, content, cwd, expected, released);
	if(!owns() || m_savePhase != SavePhase::Sent)
	{
		co_return;
	}
	const bool accepted = result && sameDraft()
		&& matchesSave(*result, fileName, content, baseline, prior, released, binding);
	if(!accepted)
	{
		// Preserve V4's provenance/code policy. Install its lock and message together
		// so a direct draftEditsChanged handler cannot interrupt the classification.
		const auto before = beforeInstall();
		const bool loaded = m_loaded;
		{
			const QSignalBlocker blocker(this);
			reportWriteFailure(result, true);
		}
		if(loaded != m_loaded)
		{
			emit draftEditsChanged();
		}
		if(owns() && before.error != m_errorText)
		{
			emit errorTextChanged();
		}
		if(owns())
		{
			finishFailure();
		}
		co_return;
	}

	const bool noChanges = wasSubscribed && prior && result->subscriptionEdits
		&& prior->revision == result->subscriptionEdits->revision;
	applyServerInfo(*result, false);
	if(!owns())
	{
		co_return;
	}
	const auto clean = [&] {
		return current() && version + 1 == m_draftSerial && canEdit() && !isDirty();
	};
	if(!clean())
	{
		finishFailure();
		co_return;
	}
	const auto message = noChanges
		? tr("No changes to save.")
		: m_selectedFileActive ? tr("Saved %1 — click Reload to apply").arg(m_selectedFile)
		                       : tr("Saved backup profile %1").arg(m_selectedFile);
	const auto warning = result->warnings.isEmpty() ? QString() : toastText(result->warnings.join(u"; "_s));
	m_savePhase = SavePhase::None;
	setSaving(false);
	if(!current())
	{
		co_return;
	}
	if(!clean())
	{
		emit saveFailed();
		co_return;
	}
	emit saved();
	if(clean())
	{
		emit toastRequested(ToastLevel::Info, message);
	}
	if(clean() && !warning.isEmpty())
	{
		emit toastRequested(ToastLevel::Warn, warning);
	}
}

QCoro::Task<> ConfigEditorController::createTask(std::optional<QString> label,
                                                  bool cloneCurrent,
                                                  std::optional<QString> file,
                                                  std::optional<proto::ConfigSubscriptionInput> subscription)
{
	++m_fetchSerial;
	const int epoch = m_mutationEpoch;
	const auto version = m_draftSerial;
	const bool isSubscription = subscription.has_value();
	const QPointer<ConfigEditorController> self(this);
	setSaving(true);
	const auto result = co_await m_connection.backend().client().createConfigFile(
		std::move(label), cloneCurrent, std::nullopt, optionalCwd(), std::move(file), std::move(subscription));
	if(!self || epoch != m_mutationEpoch)
	{
		co_return;
	}
	setSaving(false);
	if(version != m_draftSerial || !writable() || !result || !validSelection(*result)
	   || isSubscription != result->subscriptionEdits.has_value())
	{
		reportWriteFailure(result);
		co_return;
	}
	applyServerInfo(*result, true);
	QString message;
	if(isSubscription)
	{
		message = tr("Created subscription profile %1").arg(m_selectedFile);
	}
	else
	{
		message = m_selectedFileActive
			? tr("Created %1 — click Reload to apply").arg(m_selectedFile)
			: tr("Created backup profile %1").arg(m_selectedFile);
	}
	emit toastRequested(ToastLevel::Info, message);
	if(!result->warnings.isEmpty())
	{
		emit toastRequested(ToastLevel::Warn, toastText(result->warnings.join(u"; "_s)));
	}
}

QCoro::Task<> ConfigEditorController::setSubscriptionTask(QString fileName, std::optional<proto::ConfigSubscriptionInput> subscription)
{
	++m_fetchSerial;
	const int epoch = m_mutationEpoch;
	const auto version = m_draftSerial;
	const bool linking = subscription.has_value();
	const bool missingUnlink = !linking && m_selectedFileSubscribed && !m_selectedFileExists && !m_selectedFileActive;
	const QPointer<ConfigEditorController> self(this);
	setSaving(true);
	const auto result = co_await m_connection.backend().client().setConfigSubscription(
		fileName, std::move(subscription), optionalCwd(), expectedRevision());
	if(!self || epoch != m_mutationEpoch)
	{
		co_return;
	}
	setSaving(false);
	if(version != m_draftSerial || !writable() || !result)
	{
		reportWriteFailure(result);
		co_return;
	}
	const bool fallback = missingUnlink && std::none_of(result->files.cbegin(), result->files.cend(), [&](const auto& entry) {
		return entry.file == fileName;
	});
	if(!validSelection(*result, fallback) || (!fallback && (result->selectedFile != fileName || linking != result->subscriptionEdits.has_value())))
	{
		reportWriteFailure(result);
		co_return;
	}
	applyServerInfo(*result, false);
	emit toastRequested(ToastLevel::Info,
	                    linking
	                        ? tr("Subscription updated")
	                        : tr("Detached from remote subscription — local file kept"));
	if(!result->warnings.isEmpty())
	{
		emit toastRequested(ToastLevel::Warn, toastText(result->warnings.join(u"; "_s)));
	}
}

QCoro::Task<> ConfigEditorController::refreshSubscriptionTask(QString fileName)
{
	const int serial = ++m_fetchSerial;
	const auto version = m_draftSerial;
	const QPointer<ConfigEditorController> self(this);
	setLoading(true);
	const auto result = co_await m_connection.backend().client().refreshConfigSubscription(fileName, optionalCwd());
	if(!self || serial != m_fetchSerial)
	{
		co_return;
	}
	setLoading(false);
	if(version != m_draftSerial || !writable())
	{
		setErrorText(editError({}));
		co_return;
	}
	if(!result)
	{
		setErrorText(editError(result.error().code));
		if(!m_dirty && m_selectedFile == fileName)
		{
			co_await fetchTask(fileName, false);
		}
		co_return;
	}
	if(result->selectedFile != fileName || !validSelection(*result) || !result->subscriptionEdits)
	{
		setErrorText(editError({}));
		co_return;
	}
	applyServerInfo(*result, false);
	if(editStatus() != "ready"_L1)
	{
		setErrorText(editError(u"config_conflict"_s));
		co_return;
	}
	emit toastRequested(ToastLevel::Info, tr("Refreshed subscription %1").arg(m_selectedFile));
	if(!result->warnings.isEmpty())
	{
		emit toastRequested(ToastLevel::Warn, toastText(result->warnings.join(u"; "_s)));
	}
}

QCoro::Task<> ConfigEditorController::activateTask(QString fileName)
{
	++m_fetchSerial;
	const int epoch = m_mutationEpoch;
	const auto version = m_draftSerial;
	const QPointer<ConfigEditorController> self(this);
	setSaving(true);
	const auto result = co_await m_connection.backend().client().selectConfigFile(fileName, optionalCwd());
	if(!self || epoch != m_mutationEpoch)
	{
		co_return;
	}
	setSaving(false);
	if(version != m_draftSerial || !writable() || !result || !validSelection(*result, true))
	{
		reportWriteFailure(result);
		co_return;
	}
	applyServerInfo(*result, false);
	emit toastRequested(ToastLevel::Info, tr("Activated configuration profile — click Reload to apply"));
	if(!result->warnings.isEmpty())
	{
		emit toastRequested(ToastLevel::Warn, toastText(result->warnings.join(u"; "_s)));
	}
}

QCoro::Task<> ConfigEditorController::deleteTask(QString fileName, bool wasActive, bool wasExternal)
{
	++m_fetchSerial;
	const int epoch = m_mutationEpoch;
	const auto version = m_draftSerial;
	const QPointer<ConfigEditorController> self(this);
	setSaving(true);
	const auto result = co_await m_connection.backend().client().deleteConfigFile(fileName, optionalCwd(), expectedRevision());
	if(!self || epoch != m_mutationEpoch)
	{
		co_return;
	}
	setSaving(false);
	if(version != m_draftSerial || !writable() || !result || !validSelection(*result))
	{
		reportWriteFailure(result);
		co_return;
	}
	applyServerInfo(*result, false);
	QString message;
	if(wasExternal)
	{
		message = tr("Removed reference to %1").arg(fileName);
	}
	else if(wasActive || fileName == u"ref.json"_s)
	{
		message = tr("Deleted %1 — click Reload to apply").arg(fileName);
	}
	else
	{
		message = tr("Deleted %1").arg(fileName);
	}
	emit toastRequested(ToastLevel::Info, message);
	if(!result->warnings.isEmpty())
	{
		emit toastRequested(ToastLevel::Warn, toastText(result->warnings.join(u"; "_s)));
	}
}

QCoro::Task<> ConfigEditorController::reloadTask()
{
	const QString currentFile = m_selectedFile;
	const bool isActive = m_selectedFileActive;
	const bool isSubscribed = m_selectedFileSubscribed;
	if(!isActive && isSubscribed)
	{
		co_await refreshSubscriptionTask(currentFile);
		co_return;
	}
	const int serial = ++m_fetchSerial;
	const auto version = m_draftSerial;
	const QPointer<ConfigEditorController> self(this);
	setLoading(true);
	if(isActive)
	{
		const auto reloaded = co_await m_backendConfig.reload(optionalCwd());
		if(!self || serial != m_fetchSerial)
		{
			co_return;
		}
		if(!reloaded)
		{
			setLoading(false);
			setErrorText(isSubscribed ? editError(reloaded.error().code) : reloaded.error().message);
			if(isSubscribed && !m_dirty && version == m_draftSerial && writable() && currentFile == m_selectedFile)
			{
				co_await fetchTask(currentFile, false);
			}
			co_return;
		}
		std::optional<QString> targetFile = currentFile.isEmpty() ? std::nullopt : std::optional<QString>(currentFile);
		auto filesResult = co_await m_connection.backend().client().getConfigFiles(targetFile, optionalCwd());
		if(!self || serial != m_fetchSerial)
		{
			co_return;
		}
		if(!filesResult && targetFile && *targetFile != "ref.json"_L1 && filesResult.error().code == "not_found"_L1)
		{
			targetFile.reset();
			filesResult = co_await m_connection.backend().client().getConfigFiles(std::nullopt, optionalCwd());
			if(!self || serial != m_fetchSerial)
			{
				co_return;
			}
		}
		setLoading(false);
		if(!self || serial != m_fetchSerial)
		{
			co_return;
		}
		if(version != m_draftSerial || !writable() || (filesResult && (!validSelection(*filesResult, !targetFile)
		   || (targetFile && filesResult->selectedFile != *targetFile))))
		{
			setErrorText(editError({}));
			co_return;
		}
		if(!filesResult)
		{
			setErrorText(editError({}));
			co_return;
		}
		applyServerInfo(*filesResult, false);
		if(m_selectedFileSubscribed && editStatus() != "ready"_L1)
		{
			setErrorText(editError(u"config_conflict"_s));
			co_return;
		}
		emit toastRequested(ToastLevel::Info, tr("Configuration reloaded"));
		if(!reloaded->warnings.isEmpty())
		{
			emit toastRequested(ToastLevel::Warn, toastText(reloaded->warnings.join(u"; "_s)));
		}
		co_return;
	}
	std::optional<QString> targetFile = currentFile.isEmpty() ? std::nullopt : std::optional<QString>(currentFile);
	auto filesResult = co_await m_connection.backend().client().getConfigFiles(targetFile, optionalCwd());
	if(!self || serial != m_fetchSerial)
	{
		co_return;
	}
	if(!filesResult && targetFile && *targetFile != "ref.json"_L1 && filesResult.error().code == "not_found"_L1)
	{
		targetFile.reset();
		filesResult = co_await m_connection.backend().client().getConfigFiles(std::nullopt, optionalCwd());
		if(!self || serial != m_fetchSerial)
		{
			co_return;
		}
	}
	setLoading(false);
	if(!self || serial != m_fetchSerial)
	{
		co_return;
	}
	if(version != m_draftSerial || !writable() || (filesResult && (!validSelection(*filesResult, !targetFile)
	   || (targetFile && filesResult->selectedFile != *targetFile))))
	{
		setErrorText(editError({}));
		co_return;
	}
	if(!filesResult)
	{
		setErrorText(editError({}));
		co_return;
	}
	applyServerInfo(*filesResult, false);
	emit toastRequested(ToastLevel::Info, tr("Reloaded %1").arg(m_selectedFile));
}

void ConfigEditorController::reset()
{
	const auto before = beforeInstall();
	const bool busy = isBusy();
	const bool failed = m_savePhase == SavePhase::Preparing || m_savePhase == SavePhase::Sent;
	m_savePhase = SavePhase::None;
	m_changesTimer.stop();
	m_changesDirty = false;
	m_draftEditsPending = false;
	m_loaded = false;
	m_savedBinding.reset();
	++m_fetchSerial;
	++m_mutationEpoch;
	m_loading = m_saving = false;
	m_errorText.clear();
	m_parseError.clear();
	m_cwd.clear();
	m_configDir.clear();
	m_files.clear();
	m_selectedFile = u"ref.json"_s;
	m_selectedFileActive = true;
	m_selectedFileExists = false;
	m_selectedFileExternal = false;
	m_selectedFileSubscribed = false;
	m_selectedSubscription.clear();
	m_hasJsoncOverride = false;
	m_envConfigOverride.clear();
	m_projectOverrides.clear();
	m_warnings.clear();
	m_envStatus.clear();
	m_patcher = ConfigJsonPatcher();
	m_baselineRoot = OrderedJsonObject();
	m_baselineRawText = u"{}\n"_s;
	m_hasValidBaseline = true;
	m_edits.reset();
	m_rawText = m_baselineRawText;
	++m_revision;
	restoreSavedEdits();
	m_dirty = false;
	notifyInstalled(before, Installation::Reset, busy, failed);
}

} // namespace refgui::workspace
