#include "workspace/config_editor_controller.h"

#include <QPointer>
#include <QSet>
#include <QSignalBlocker>
#include <QUuid>
#include <algorithm>
#include <utility>

using namespace Qt::StringLiterals;

namespace refgui::workspace
{
namespace
{
constexpr qsizetype MaxResetSteps = 12;

bool isRuleBlock(const QStringList& path)
{
	if(path.size() != 1 && !(path.size() == 3 && (path.first() == "agent"_L1 || path.first() == "mode"_L1)))
	{
		return false;
	}
	return path.last() == "permission"_L1 || path.last() == "delay"_L1 || path.last() == "tools"_L1;
}

// These are hints for selecting changes, not a client-side patch to be applied or saved.
// The server validates every target against the actual subscription and the complete draft.
void collectChanges(const OrderedJsonValue& before, const OrderedJsonValue& after, const QStringList& path,
                    QList<proto::ConfigChange>& changes)
{
	if(before == after)
	{
		return;
	}
	if(!isRuleBlock(path) && (before.isObject() || before.isUndefined()) && after.isObject()
	   && (before.isObject() || !after.toObject().isEmpty()))
	{
		const auto oldObject = before.toObject();
		const auto newObject = after.toObject();
		for(const auto& entry : oldObject.entries())
		{
			collectChanges(entry.value, newObject.value(entry.key), path + QStringList{entry.key}, changes);
		}
		for(const auto& entry : newObject.entries())
		{
			if(!oldObject.contains(entry.key))
			{
				collectChanges({}, entry.value, path + QStringList{entry.key}, changes);
			}
		}
		return;
	}
	const auto kind = after.isUndefined() ? u"removed"_s : before.isUndefined() ? u"added"_s : u"set"_s;
	changes.append(proto::ConfigChange{.path = path, .kind = kind});
}

bool isPrefix(const QStringList& path, const QStringList& other)
{
	return !path.isEmpty() && path.size() <= other.size() && std::equal(path.cbegin(), path.cend(), other.cbegin());
}

struct Alias
{
	qsizetype index;
	QStringList names;
};

std::optional<Alias> aliasAt(const QStringList& path)
{
	if(path.size() < 3)
	{
		return std::nullopt;
	}
	static const Alias base{3, {u"baseURL"_s, u"baseUrl"_s, u"base_url"_s}};
	static const Alias api{3, {u"apiKey"_s, u"api_key"_s}};
	static const Alias reasoning{4, {u"reasoning"_s, u"thinking"_s}};
	static const Alias disable{2, {u"disable"_s, u"disabled"_s}};
	static const Alias spawn{2, {u"can_spawn"_s, u"spawn"_s}};
	static const Alias env{2, {u"environment"_s, u"env"_s}};
	const auto match = [&](const Alias& alias) -> std::optional<Alias> {
		if(path.size() > alias.index && alias.names.contains(path.at(alias.index)))
		{
			return alias;
		}
		return std::nullopt;
	};
	if(path.first() == "provider"_L1 && path.at(2) == "options"_L1)
	{
		return match(base).or_else([&] { return match(api); });
	}
	if(path.first() == "provider"_L1 && path.at(2) == "models"_L1)
	{
		return match(reasoning);
	}
	if(path.first() == "agent"_L1 || path.first() == "mode"_L1)
	{
		return match(disable).or_else([&] { return match(spawn); });
	}
	return path.first() == "mcp"_L1 ? match(env) : std::nullopt;
}

QStringList groupPath(QStringList path)
{
	if(const auto alias = aliasAt(path))
	{
		path[alias->index] = alias->names.first();
	}
	return path;
}

bool hits(const QSet<QStringList>& groups, const QStringList& path)
{
	auto prefix = groupPath(path);
	while(!prefix.isEmpty())
	{
		if(groups.contains(prefix))
		{
			return true;
		}
		prefix.removeLast();
	}
	return false;
}

bool currentTarget(const proto::ResetTarget& target, const QList<proto::ConfigChange>& changes,
                   const proto::SubscriptionEdits& saved, const QStringList& released)
{
	if(target.all)
	{
		return true;
	}
	const QSet<QString> ids(target.ids.cbegin(), target.ids.cend());
	const QSet<QStringList> paths(target.draftPaths.cbegin(), target.draftPaths.cend());
	if((ids.isEmpty() && paths.isEmpty()) || ids.size() != target.ids.size() || paths.size() != target.draftPaths.size())
	{
		return false;
	}
	QSet<QString> currentIds;
	QSet<QStringList> currentDraft;
	for(const auto& item : changes)
	{
		if(item.id && !released.contains(*item.id))
		{
			currentIds.insert(*item.id);
		}
		else if(!item.id && !item.path.isEmpty())
		{
			currentDraft.insert(item.path);
		}
	}
	if(!currentIds.contains(ids) || !currentDraft.contains(paths))
	{
		return false;
	}
	// Replacing a parent does not grant permission to release its visible children.
	QSet<QStringList> groups;
	for(const auto& path : paths)
	{
		groups.insert(groupPath(path));
	}
	const auto coveredChild = [&](const proto::ConfigChange& pin) {
		return pin.id && !released.contains(*pin.id) && !ids.contains(*pin.id) && pin.path.size() > 1
			&& hits(groups, pin.path.mid(0, pin.path.size() - 1));
	};
	return std::none_of(saved.changes.cbegin(), saved.changes.cend(), coveredChild)
		&& std::none_of(changes.cbegin(), changes.cend(), coveredChild);
}

using SavedPaths = QMap<QString, QStringList>;
using PutKinds = QMap<QString, QString>;

bool validPreviewChanges(const QList<proto::ConfigChange>& changes, const SavedPaths& saved)
{
	// The protocol reader already rejects duplicate or released IDs and unnamed non-deletions.
	QSet<QStringList> visible;
	for(const auto& item : changes)
	{
		if(item.blocked || (!item.path.isEmpty() && visible.contains(item.path)))
		{
			return false;
		}
		visible.insert(item.path);
		if(!item.id)
		{
			continue;
		}
		const auto old = saved.constFind(*item.id);
		if(old == saved.cend() || (!old->isEmpty() && !item.path.isEmpty() && *old != item.path))
		{
			return false;
		}
	}
	return true;
}

constexpr qsizetype MaxPathDepth = 64;
constexpr qsizetype MaxChanges = 4096;

struct AliasFacts
{
	QSet<QString> present;
	QSet<QString> written;
	QSet<QString> whole;
};

struct ScopeIndex
{
	SavedPaths paths;
	QSet<QStringList> literal;
	QSet<QStringList> parents;
	QMap<QStringList, AliasFacts> aliases;
};

AliasFacts factsAt(const QStringList& root, const Alias& alias, const OrderedJsonObject& baseline)
{
	AliasFacts facts;
	const auto parent = ConfigJsonPatcher(baseline).orderedValueAt(root.mid(0, alias.index)).toObject();
	for(const auto& name : alias.names)
	{
		if(parent.contains(name))
		{
			facts.present.insert(name);
		}
	}
	return facts;
}

// check_aliases tests the original patch, not a put made by the draft or by a preview.
bool compatible(const AliasFacts& facts, const QString& spelling, bool wholeRemoval)
{
	for(const auto& name : facts.present)
	{
		if(name != spelling && !facts.written.contains(name))
		{
			return false;
		}
	}
	return facts.written.isEmpty() || (facts.written.size() == 1 && (facts.written.contains(spelling) || wholeRemoval));
}

std::optional<ScopeIndex> indexScope(const proto::SubscriptionEdits& saved, const SavedPaths& known,
                                     const OrderedJsonObject& baseline)
{
	ScopeIndex index;
	for(const auto& pin : saved.changes)
	{
		const auto path = pin.path.isEmpty() ? known.value(*pin.id) : pin.path;
		index.paths.insert(*pin.id, path);
		if(path.isEmpty())
		{
			continue;
		}
		if(path.size() > MaxPathDepth || index.literal.contains(path) || index.parents.contains(path))
		{
			return std::nullopt;
		}
		const bool removed = pin.kind == "removed"_L1;
		OrderedJsonValue node(baseline);
		QStringList prefix;
		for(const auto& key : path)
		{
			if(index.literal.contains(prefix) || isRuleBlock(prefix) || (!node.isObject() && !node.isUndefined()))
			{
				return std::nullopt;
			}
			index.parents.insert(prefix);
			prefix.append(key);
			node = node.toObject().value(key);
		}
		if(node.isUndefined() != removed)
		{
			return std::nullopt;
		}
		index.literal.insert(path);
		if(const auto alias = aliasAt(path))
		{
			const auto root = groupPath(path.mid(0, alias->index + 1));
			if(!index.aliases.contains(root))
			{
				index.aliases.insert(root, factsAt(root, *alias, baseline));
			}
			auto& facts = index.aliases[root];
			if(!removed)
			{
				facts.written.insert(path.at(alias->index));
			}
			else if(path.size() == root.size())
			{
				facts.whole.insert(path.last());
			}
		}
	}
	for(const auto& path : std::as_const(index.paths))
	{
		if(const auto alias = aliasAt(path))
		{
			const auto facts = index.aliases.value(groupPath(path.mid(0, alias->index + 1)));
			const auto& name = path.at(alias->index);
			if(!compatible(facts, name, facts.whole.contains(name)))
			{
				return std::nullopt;
			}
		}
	}
	return index;
}

// Mirror subscription_patch::public_removal, not the UI label allowlist.
bool publicRemoval(const QStringList& path)
{
	static const QSet<QString> roots{
		u"$name"_s, u"$schema"_s, u"model"_s, u"small_model"_s, u"default_agent"_s, u"permission"_s,
		u"delay"_s, u"tools"_s, u"provider"_s, u"enabled_providers"_s, u"disabled_providers"_s,
		u"agent"_s, u"mode"_s, u"mcp"_s, u"command"_s, u"proxy"_s, u"update"_s, u"retry"_s,
		u"instructions"_s, u"images"_s, u"compaction"_s, u"skills"_s, u"tui"_s,
	};
	static const QSet<QStringList> fields{
		{u"retry"_s, u"max_delay"_s}, {u"retry"_s, u"respect_headers"_s},
		{u"retry"_s, u"respect_body_fields"_s}, {u"retry"_s, u"parse_error_text"_s},
		{u"images"_s, u"auto_resize"_s}, {u"update"_s, u"check"_s},
		{u"update"_s, u"prerelease"_s}, {u"update"_s, u"auto_download"_s},
		{u"compaction"_s, u"auto"_s}, {u"compaction"_s, u"recommend"_s}, {u"compaction"_s, u"threshold"_s},
	};
	return path.size() == 1 ? roots.contains(path.first()) : path.size() == 2 && fields.contains(path);
}

bool literalPresent(const OrderedJsonObject& result, const QStringList& path)
{
	OrderedJsonValue node(result);
	for(const auto& key : path)
	{
		if(!node.isObject())
		{
			return false;
		}
		node = node.toObject().value(key);
	}
	return !path.isEmpty() && !node.isUndefined();
}

struct CheckedScope
{
	ScopeIndex index;
	SavedPaths next;
	PutKinds nextPuts;
};

// Follow only IDs from S. Neither omitted rows nor new Save IDs establish an
// old location. Newly disclosed paths constrain the original Remove, not a Put.
std::optional<CheckedScope> checkedScope(const proto::SubscriptionEdits& prior, const SavedPaths& known,
                                         const PutKinds& puts, const QList<proto::ConfigChange>& changes,
                                         const OrderedJsonObject& baseline, const OrderedJsonObject& result, bool receipt)
{
	if(prior.changes.size() > MaxChanges || changes.size() > MaxChanges)
	{
		return std::nullopt;
	}
	QMap<QString, proto::ConfigChange> saved;
	for(const auto& pin : prior.changes)
	{
		saved.insert(*pin.id, pin);
	}
	for(auto it = known.cbegin(); it != known.cend(); ++it)
	{
		const auto pin = saved.constFind(it.key());
		if(pin == saved.cend() || pin->kind != "removed"_L1 || !pin->path.isEmpty() || it->isEmpty() || publicRemoval(*it))
		{
			return std::nullopt;
		}
	}
	for(auto it = puts.cbegin(); it != puts.cend(); ++it)
	{
		const auto pin = saved.constFind(it.key());
		if(pin == saved.cend() || pin->kind != "removed"_L1 || (pin->path.isEmpty() && !known.contains(it.key()))
		   || (*it != "set"_L1 && *it != "added"_L1))
		{
			return std::nullopt;
		}
	}
	auto next = known;
	auto nextPuts = puts;
	for(const auto& row : changes)
	{
		if(!row.id)
		{
			continue;
		}
		const auto pin = saved.constFind(*row.id);
		if(pin == saved.cend())
		{
			if(receipt)
			{
				continue;
			}
			return std::nullopt;
		}
		const auto old = pin->path.isEmpty() ? known.value(*row.id) : pin->path;
		if(row.path.size() > MaxPathDepth || (!row.path.isEmpty() && !old.isEmpty() && old != row.path))
		{
			return std::nullopt;
		}
		// A saved addition cannot turn into a tombstone. A saved Remove can
		// survive again even after a preview disclosed it as an addition.
		if(row.kind == "removed"_L1 && pin->kind == "added"_L1)
		{
			return std::nullopt;
		}
		if(row.path.isEmpty())
		{
			// Protocol validation permits only a redacted Remove here.
			if(!old.isEmpty() && literalPresent(result, old))
			{
				return std::nullopt;
			}
			continue;
		}
		if(pin->path.isEmpty())
		{
			if((row.kind != "set"_L1 && row.kind != "added"_L1) || publicRemoval(row.path)
			   || !literalPresent(result, row.path))
			{
				return std::nullopt;
			}
			next.insert(*row.id, row.path);
		}
		if(row.kind != "removed"_L1)
		{
			// The same latest document determines set vs added throughout this revision.
			const bool wasRemoval = pin->kind == "removed"_L1;
			const auto expected = wasRemoval ? puts.value(*row.id) : pin->kind;
			if(!expected.isEmpty() && expected != row.kind)
			{
				return std::nullopt;
			}
			if(wasRemoval)
			{
				nextPuts.insert(*row.id, row.kind);
			}
		}
	}
	auto index = indexScope(prior, next, baseline);
	if(!index)
	{
		return std::nullopt;
	}
	return CheckedScope{std::move(*index), std::move(next), std::move(nextPuts)};
}

// A missing ancestor can hide a tombstone. A rule, scalar or atomic saved operation cannot.
bool removalSpace(const QStringList& path, const OrderedJsonObject& baseline, const ScopeIndex& index, bool below)
{
	if(path.isEmpty() || path.size() + int(below) > MaxPathDepth || (!below && index.parents.contains(path)))
	{
		return false;
	}
	if(const auto alias = aliasAt(path))
	{
		const auto root = groupPath(path.mid(0, alias->index + 1));
		const auto it = index.aliases.constFind(root);
		const auto facts = it == index.aliases.cend() ? factsAt(root, *alias, baseline) : *it;
		if(!compatible(facts, path.at(alias->index), !below && path.size() == root.size()))
		{
			return false;
		}
	}
	OrderedJsonValue node(baseline);
	QStringList prefix;
	for(const auto& key : path)
	{
		if(isRuleBlock(prefix) || (!node.isObject() && !node.isUndefined()))
		{
			return false;
		}
		prefix.append(key);
		if(index.literal.contains(prefix))
		{
			return false;
		}
		node = node.toObject().value(key);
	}
	return below ? !isRuleBlock(path) && (node.isUndefined() || node.isObject()) : node.isUndefined();
}

bool wholeSlot(const QStringList& path, const OrderedJsonObject& baseline, const ScopeIndex& index)
{
	return removalSpace(path, baseline, index, false);
}

bool canHideBelow(const QStringList& path, const OrderedJsonObject& baseline, const ScopeIndex& index)
{
	return removalSpace(path, baseline, index, true);
}

struct PathSide
{
	QSet<QStringList> exact, prefixes;
};

struct ReleaseCut
{
	PathSide released, kept;
};

bool touches(const PathSide& side, const QStringList& path)
{
	return !path.isEmpty() && (hits(side.exact, path) || side.prefixes.contains(groupPath(path)));
}

void addPath(PathSide& side, QStringList path)
{
	path = groupPath(std::move(path));
	side.exact.insert(path);
	while(!path.isEmpty())
	{
		side.prefixes.insert(path);
		path.removeLast();
	}
}

// Only the returned operations compete for literal slots. The old index can
// locate a redacted Remove, but its other rows are not part of this patch.
std::optional<PathSide> checkBody(const QList<proto::ConfigChange>& changes, const ScopeIndex& old,
                                  const proto::SubscriptionEdits& prior, const QSet<QString>& released,
                                  const OrderedJsonObject& baseline, const OrderedJsonObject& result,
                                  const OrderedJsonObject* sent)
{
	// A retained operation owns only its exact literal path, not its aliases or descendants.
	QMap<QStringList, proto::ConfigChange> owners;
	for(const auto& pin : prior.changes)
	{
		const auto path = old.paths.value(*pin.id);
		if(!path.isEmpty() && !released.contains(*pin.id))
		{
			owners.insert(path, pin);
		}
	}

	QSet<QStringList> literal, parents;
	for(const auto& row : changes)
	{
		const bool removed = row.kind == "removed"_L1;
		auto path = row.path;
		if(path.isEmpty())
		{
			if(!removed || !row.id)
			{
				return std::nullopt;
			}
			path = old.paths.value(*row.id);
			if(path.isEmpty())
			{
				continue;
			}
		}
		if(path.size() > MaxPathDepth || literal.contains(path) || parents.contains(path))
		{
			return std::nullopt;
		}
		const auto owner = owners.constFind(path);
		if(owner != owners.cend() && (!row.id || row.id != owner->id))
		{
			return std::nullopt;
		}
		if(removed)
		{
			const bool visible = publicRemoval(path) || (!row.id && sent && literalPresent(baseline, path));
			if(visible == row.path.isEmpty())
			{
				return std::nullopt;
			}
		}
		OrderedJsonValue node(result);
		QStringList prefix;
		for(const auto& key : std::as_const(path))
		{
			if(literal.contains(prefix) || isRuleBlock(prefix) || (!node.isObject() && !node.isUndefined()))
			{
				return std::nullopt;
			}
			parents.insert(prefix);
			prefix.append(key);
			node = node.toObject().value(key);
		}
		if(node.isUndefined() != removed)
		{
			return std::nullopt;
		}
		// After a Remove, adding a nonempty ordinary object splits it into fresh child operations.
		if(owner != owners.cend() && owner->kind == "removed"_L1 && row.kind == "added"_L1
		   && node.isObject() && !node.toObject().isEmpty() && !isRuleBlock(path))
		{
			return std::nullopt;
		}
		literal.insert(path);
	}

	// Compare disjoint subtrees only. A Save already checked the whole draft.
	if(sent)
	{
		const ConfigJsonPatcher after(result);
		for(const auto& path : std::as_const(literal))
		{
			OrderedJsonValue before(*sent);
			for(const auto& key : path)
			{
				if(before.isUndefined())
				{
					break;
				}
				if(!before.isObject())
				{
					return std::nullopt;
				}
				before = before.toObject().value(key);
			}
			if(before != after.orderedValueAt(path))
			{
				return std::nullopt;
			}
		}
	}
	PathSide live;
	for(const auto& path : std::as_const(literal))
	{
		addPath(live, path);
	}
	return live;
}

// Our releases come from select(): hitting an ancestor hits its descendants,
// and hitting a descendant alone would leave a forbidden unselected ancestor.
// This is not a requirement on the lineage of a fresh Get (e.g. Legacy Save).
std::optional<ReleaseCut> releaseCut(const ScopeIndex& index, const QSet<QString>& ids)
{
	ReleaseCut cut;
	for(auto it = index.paths.cbegin(); it != index.paths.cend(); ++it)
	{
		if(it->isEmpty())
		{
			continue;
		}
		const bool released = ids.contains(it.key());
		if(touches(released ? cut.kept : cut.released, *it))
		{
			return std::nullopt;
		}
		addPath(released ? cut.released : cut.kept, *it);
	}
	return cut;
}

// A reverse target must be an unknown saved Remove. With a competing Put only the
// entire other spelling can work. With only Removes, try the shortest legal prefix
// that would not hit a retained operation; it covers every more specific such target.
bool possibleExtras(const ScopeIndex& index, const ReleaseCut& priorCut, const ReleaseCut& nextCut,
                    const PathSide& live, const QSet<QStringList>& groups, const QStringList& extra,
                    qsizetype hiddenTargets, const proto::ResetTarget& target, const OrderedJsonObject& baseline)
{
	const QSet<QStringList> drafts(target.draftPaths.cbegin(), target.draftPaths.cend());
	const auto available = [&](const QStringList& path) {
		return !drafts.contains(path) && !touches(priorCut.released, path) && !touches(nextCut.kept, path)
			&& !touches(live, path) && wholeSlot(path, baseline, index);
	};
	qsizetype hidden = 0;
	QSet<QStringList> reverse;
	QSet<QStringList> reserved;
	for(const auto& id : extra)
	{
		const auto path = index.paths.value(id);
		if(path.isEmpty())
		{
			++hidden;
			continue;
		}
		const auto alias = aliasAt(path);
		if(!alias || !hiddenTargets)
		{
			return false;
		}
		const auto root = groupPath(path.mid(0, alias->index + 1));
		const auto limit = index.aliases.value(root).written.isEmpty() ? path.size() : root.size();
		bool found = false;
		for(auto n = root.size(); n <= limit && !found; ++n)
		{
			auto candidate = groupPath(path.mid(0, n));
			QStringList only;
			int choices = 0;
			for(const auto& name : alias->names)
			{
				candidate[alias->index] = name;
				if(available(candidate))
				{
					only = candidate;
					++choices;
				}
			}
			if(choices > 0)
			{
				reverse.insert(groupPath(candidate));
				found = true;
				if(choices == 1)
				{
					reserved.insert(only);
				}
			}
		}
		if(!found || reverse.size() > hiddenTargets)
		{
			return false;
		}
	}

	// Reserve one distinct whole slot per reverse target. A deep Put occupies its
	// own leaf only: when the whole group is hit, its deleted siblings can follow.
	QSet<QStringList> availablePaths;
	const auto targets = groups | reverse;
	for(const auto& group : targets)
	{
		// An already released child rules out the whole slot, not its siblings.
		if(hits(priorCut.released.exact, group))
		{
			continue;
		}
		if(const auto alias = aliasAt(group))
		{
			auto path = group;
			for(const auto& name : alias->names)
			{
				path[alias->index] = name;
				auto prefix = path;
				while(!prefix.isEmpty() && !reserved.contains(prefix))
				{
					prefix.removeLast();
				}
				if(!prefix.isEmpty() && prefix != path)
				{
					continue;
				}
				if(available(path))
				{
					availablePaths.insert(path);
				}
				if(prefix.isEmpty() && canHideBelow(path, baseline, index))
				{
					return true;
				}
			}
		}
		else if(drafts.contains(group) && canHideBelow(group, baseline, index))
		{
			return true;
		}
	}
	if(hidden + reverse.size() <= availablePaths.size())
	{
		return true;
	}
	if(hiddenTargets > reverse.size())
	{
		for(const auto& root : {u"agent"_s, u"mode"_s, u"mcp"_s, u"provider"_s})
		{
			const QStringList path{root};
			if(!live.exact.contains(path) && canHideBelow(path, baseline, index))
			{
				return true;
			}
		}
	}
	return false;
}

bool sameOutside(const OrderedJsonObject& sent, const OrderedJsonObject& result, const QSet<QString>& roots)
{
	// comparisonRoot sorts ordinary objects and keeps order and token semantics inside each entry.
	auto left = sent.entries().cbegin();
	auto right = result.entries().cbegin();
	for(;;)
	{
		while(left != sent.entries().cend() && roots.contains(left->key))
		{
			++left;
		}
		while(right != result.entries().cend() && roots.contains(right->key))
		{
			++right;
		}
		if(left == sent.entries().cend() || right == result.entries().cend())
		{
			return left == sent.entries().cend() && right == result.entries().cend();
		}
		if(*left++ != *right++)
		{
			return false;
		}
	}
}

void recoverPin(proto::ConfigChange& item, const QMap<QStringList, proto::ConfigChange>& retained)
{
	QStringList path;
	for(const auto& key : std::as_const(item.path))
	{
		path.append(key);
		const auto saved = retained.constFind(path);
		if(saved == retained.cend())
		{
			continue;
		}
		if(path != item.path)
		{
			// Only a Put keeps an entire subtree atomic after a neutral preview.
			if(saved->kind == "removed"_L1)
			{
				return;
			}
			item.path = path;
			item.kind = u"set"_s;
		}
		item.id = saved->id;
		item.blocked = saved->blocked;
		return;
	}
}

QVariantMap targetFor(const QList<proto::ConfigChange>& changes, bool modified)
{
	QStringList ids;
	QVariantList paths;
	for(const auto& item : changes)
	{
		if(item.id)
		{
			ids.append(*item.id);
		}
		else
		{
			paths.append(QVariant(item.path));
		}
	}
	return {{u"modified"_s, modified}, {u"available"_s, !changes.isEmpty()}, {u"ids"_s, ids}, {u"draftPaths"_s, paths}};
}

} // namespace

bool ConfigEditorController::writable() const
{
	return m_connection.isConnected() && !m_connection.isReadOnly() && m_connection.protocol() == proto::ProtocolVersion;
}

bool ConfigEditorController::canEdit() const
{
	return m_loaded && writable() && (!m_selectedFileSubscribed
	       || (m_edits && m_anchor && (m_edits->status == "ready"_L1 || m_edits->status == "conflict"_L1)));
}

QString ConfigEditorController::editStatus() const
{
	if(!m_selectedFileSubscribed)
	{
		return {};
	}
	if(m_edits && m_edits->status == "conflict"_L1 && !m_releaseIds.isEmpty())
	{
		// Only the draft has resolved the conflict; discarding restores the server status.
		return u"ready"_s;
	}
	return m_edits ? m_edits->status : u"baseline_missing"_s;
}

std::optional<QString> ConfigEditorController::expectedRevision() const
{
	return m_edits ? std::optional<QString>(m_edits->revision) : std::nullopt;
}

QString ConfigEditorController::editError(const QString& code) const
{
	if(code == "config_conflict"_L1)
	{
		return tr("Reset the conflicting changes together or reset all. Your draft has not been replaced.");
	}
	if(code == "config_trust_required"_L1)
	{
		return tr("The destination changed. Review the source and create a separate subscription.");
	}
	if(code == "invalid_reset"_L1)
	{
		return tr("This change cannot be reset separately. Check the draft or reset the entire block.");
	}
	if(code == "config_commit_unknown"_L1)
	{
		return tr("Save outcome unknown. Keep a copy and reload before retrying.");
	}
	return tr("Configuration is stale or unavailable. Keep a copy of your draft and reload.");
}

bool ConfigEditorController::restoreSavedEdits()
{
	m_releaseIds.clear();
	m_anchor.reset();
	if(m_edits)
	{
		if(const auto root = ConfigJsonPatcher::comparisonRoot(m_baselineRawText))
		{
			m_anchor = *root;
		}
	}
	m_origins.clear();
	m_anchorChanges = m_edits ? m_edits->changes : QList<proto::ConfigChange>{};
	m_changes = m_anchorChanges;
	m_selectionStart = m_selectionEnd = 0;
	return clearDraftSteps();
}

void ConfigEditorController::clearResetHistory()
{
	m_knownPaths.clear();
	const bool revoked = clearDraftSteps();
	const QPointer<ConfigEditorController> self(this);
	if(revoked)
	{
		emit busyStateChanged();
	}
	if(self)
	{
		emit draftEditsChanged();
	}
}

bool ConfigEditorController::clearDraftSteps()
{
	++m_draftSerial;
	const bool revoked = m_resetReview.has_value();
	m_resetReview.reset();
	m_undo.clear();
	m_redo.clear();
	return revoked;
}

void ConfigEditorController::updateChanges(bool branch)
{
	++m_draftSerial;
	clearReview();
	if(branch)
	{
		m_redo.clear();
	}
	m_changes = m_anchorChanges;
	if(m_edits && m_anchor && m_parseError.isEmpty())
	{
		const auto root = ConfigJsonPatcher::comparisonRoot(m_rawText);
		if(!root)
		{
			setParseError(root.error().message);
			emit draftEditsChanged();
			return;
		}
		const ConfigJsonPatcher current(*root);
		QMap<QStringList, proto::ConfigChange> retained;
		for(const auto& saved : std::as_const(m_edits->changes))
		{
			if(saved.id && !saved.path.isEmpty() && !m_releaseIds.contains(*saved.id))
			{
				retained.insert(saved.path, saved);
			}
		}
		QList<proto::ConfigChange> delta;
		collectChanges(OrderedJsonValue(*m_anchor), OrderedJsonValue(*root), {}, delta);
		for(const auto& change : std::as_const(delta))
		{
			// Keep the ID even if the draft appears to have returned to the upstream value.
			auto found = std::find_if(m_changes.begin(), m_changes.end(), [&](const auto& item) {
				return isPrefix(item.path, change.path);
			});
			if(found == m_changes.end())
			{
				m_changes.append(change);
			}
			else if(found->path == change.path)
			{
				if(!found->id && found->kind == "added"_L1 && change.kind == "removed"_L1)
				{
					m_changes.erase(found);
				}
				else if(change.kind == "removed"_L1 || found->kind == "removed"_L1)
				{
					found->kind = change.kind;
				}
			}
		}
		for(auto& item : m_changes)
		{
			if(!item.id)
			{
				recoverPin(item, retained);
			}
		}
		QSet<QString> seen;
		m_changes.removeIf([&](const auto& item) {
			if(item.id)
			{
				const bool duplicate = seen.contains(*item.id);
				seen.insert(*item.id);
				return duplicate;
			}
			const auto origin = m_origins.constFind(item.path);
			return origin != m_origins.cend() && origin.value() == current.orderedValueAt(item.path);
		});
	}
	emit draftEditsChanged();
}

QVariantMap ConfigEditorController::resetGroup(const QStringList& path) const
{
	QList<proto::ConfigChange> matches;
	for(const auto& item : m_changes)
	{
		if(isPrefix(path, item.path))
		{
			matches.append(item);
		}
	}
	return targetFor(matches, !matches.isEmpty());
}

QVariantMap ConfigEditorController::resetTarget(const QVariantList& paths) const
{
	bool modified = false;
	QList<proto::ConfigChange> matches;
	for(const auto& item : m_changes)
	{
		for(const auto& candidate : paths)
		{
			const auto path = candidate.toStringList();
			if(isPrefix(path, item.path))
			{
				modified = true;
				if(item.path == path)
				{
					matches.append(item);
					break;
				}
			}
		}
	}
	return targetFor(matches, modified);
}

QVariantList ConfigEditorController::subscriptionChanges() const
{
	QVariantList rows;
	QList<proto::ConfigChange> blocked;
	for(const auto& item : m_changes)
	{
		if(item.blocked)
		{
			blocked.append(item);
		}
	}
	const auto conflicts = targetFor(blocked, true);
	for(const auto& item : m_changes)
	{
		// No values or removed dynamic keys in labels, logs or errors.
		rows.append(QVariantMap{{u"path"_s, item.path}, {u"kind"_s, item.kind}, {u"blocked"_s, item.blocked},
		                        {u"target"_s, item.blocked ? conflicts : targetFor({item}, true)}});
	}
	return rows;
}

void ConfigEditorController::setDraftSelection(int start, int end)
{
	m_selectionStart = start;
	m_selectionEnd = end;
}

ConfigEditorController::DraftState ConfigEditorController::draft() const
{
	return {m_rawText, m_releaseIds, m_anchor, m_anchorChanges, m_origins, m_mode, m_selectionStart, m_selectionEnd};
}

void ConfigEditorController::resetOverrides(const QVariantMap& target, bool all)
{
	if(isBusy() || !canEdit() || !m_edits || !m_parseError.isEmpty())
	{
		return;
	}
	proto::ResetTarget selection{.all = all};
	if(!all)
	{
		selection.ids = target.value(u"ids"_s).toStringList();
		const auto paths = target.value(u"draftPaths"_s).toList();
		for(const auto& path : paths)
		{
			selection.draftPaths.append(path.toStringList());
		}
		if(!currentTarget(selection, m_changes, *m_edits, m_releaseIds))
		{
			setErrorText(editError(u"invalid_reset"_s));
			return;
		}
	}
	const QPointer<ConfigEditorController> self(this);
	const int epoch = m_mutationEpoch, serial = m_fetchSerial;
	const auto version = m_draftSerial;
	setErrorText({});
	if(!self || epoch != m_mutationEpoch || serial != m_fetchSerial || version != m_draftSerial)
	{
		return;
	}
	previewResetTask(m_selectedFile, m_edits->revision, draft(), std::move(selection));
}

bool ConfigEditorController::currentReview(const ResetReview& review) const
{
	if(review.epoch != m_mutationEpoch || review.serial != m_fetchSerial || review.version != m_draftSerial
	   || !canEdit() || !m_edits || review.file != m_selectedFile || review.expected != m_edits->revision
	   || review.before.rawText != m_rawText || review.before.releaseIds != m_releaseIds || review.before.mode != m_mode
	   || review.saved.status != m_edits->status || review.known != m_knownPaths || !m_parseError.isEmpty())
	{
		return false;
	}
	const auto same = [](const auto& a, const auto& b) {
		return a.id == b.id && a.path == b.path && a.kind == b.kind && a.blocked == b.blocked;
	};
	return std::equal(review.saved.changes.cbegin(), review.saved.changes.cend(),
	                  m_edits->changes.cbegin(), m_edits->changes.cend(), same)
		&& std::equal(review.marks.cbegin(), review.marks.cend(), m_changes.cbegin(), m_changes.cend(), same)
		&& currentTarget(review.target, m_changes, *m_edits, m_releaseIds);
}

bool ConfigEditorController::matchesSavedScope(const proto::SubscriptionEdits& prior, const KnownPaths& known,
                                                const QList<proto::ConfigChange>& changes, const OrderedJsonObject& baseline,
                                                const OrderedJsonObject& result, const QStringList& released)
{
	if(prior.status == "conflict"_L1 && released.isEmpty())
	{
		return false;
	}
	const auto scope = checkedScope(prior, known.paths, known.puts, changes, baseline, result, true);
	const QSet<QString> previous(released.cbegin(), released.cend());
	return scope && releaseCut(scope->index, previous).has_value()
		&& checkBody(changes, scope->index, prior, previous, baseline, result, nullptr).has_value();
}

std::optional<ConfigEditorController::ResetCheck> ConfigEditorController::extraReleases(const ResetReview& review) const
{
	const auto& preview = review.preview;
	const auto result = ConfigJsonPatcher::comparisonRoot(preview.rawText);
	if(!m_hasValidBaseline || preview.file != review.file || preview.revision != review.expected
	   || !result || !ConfigJsonPatcher::parseJsonc(preview.rawText))
	{
		return std::nullopt;
	}
	const QSet<QString> previous(review.before.releaseIds.cbegin(), review.before.releaseIds.cend());
	const QSet<QString> released(preview.releaseIds.cbegin(), preview.releaseIds.cend());
	SavedPaths saved;
	QSet<QString> hidden;
	for(const auto& pin : review.saved.changes)
	{
		if(pin.blocked && !released.contains(*pin.id))
		{
			return std::nullopt;
		}
		saved.insert(*pin.id, pin.path);
		if(pin.path.isEmpty())
		{
			hidden.insert(*pin.id);
		}
	}
	if(!released.contains(previous) || (review.saved.status == "conflict"_L1 && released.isEmpty())
	   || std::any_of(released.cbegin(), released.cend(), [&](const auto& id) { return !saved.contains(id); }))
	{
		return std::nullopt;
	}

	auto scope = checkedScope(review.saved, review.known.paths, review.known.puts, preview.changes,
	                          m_baselineRoot, *result, false);
	if(!scope || !validPreviewChanges(preview.changes, scope->index.paths))
	{
		return std::nullopt;
	}
	ResetCheck check;
	check.next = {std::move(scope->next), std::move(scope->nextPuts)};
	const auto& index = scope->index;
	// New evidence may disprove an earlier release even if this preview would
	// put the entire group back on one side of the cut.
	const auto priorCut = releaseCut(index, previous);
	const auto nextCut = releaseCut(index, released);
	if(!priorCut || !nextCut)
	{
		return std::nullopt;
	}
	const auto sent = ConfigJsonPatcher::comparisonRoot(review.before.rawText);
	if(!sent)
	{
		return std::nullopt;
	}
	const auto live = checkBody(preview.changes, index, review.saved, released, m_baselineRoot, *result, &*sent);
	if(!live)
	{
		return std::nullopt;
	}
	const auto& target = review.target;
	const QSet<QString> selected(target.ids.cbegin(), target.ids.cend());
	const QSet<QStringList> drafts(target.draftPaths.cbegin(), target.draftPaths.cend());
	QSet<QStringList> original, groups;
	QSet<QString> roots;
	qsizetype hiddenTargets = 0;
	for(const auto& path : drafts)
	{
		roots.insert(path.first());
		original.insert(groupPath(path));
	}
	groups = original;
	for(const auto& id : selected)
	{
		if(!released.contains(id) || previous.contains(id))
		{
			return std::nullopt;
		}
		// Selected IDs cannot occur in preview.changes. Only previously adopted evidence counts.
		const auto path = index.paths.value(id);
		if(path.isEmpty())
		{
			++hiddenTargets;
			continue;
		}
		roots.insert(path.first());
		groups.insert(groupPath(path));
		if(!saved.value(id).isEmpty())
		{
			original.insert(groupPath(path));
		}
	}
	for(const auto& group : std::as_const(groups))
	{
		if(touches(nextCut->kept, group) || touches(*live, group))
		{
			return std::nullopt;
		}
	}
	for(auto it = index.paths.cbegin(); it != index.paths.cend(); ++it)
	{
		// A newly released path was hit by this selection. Older releases can be re-edited.
		if(previous.contains(it.key()))
		{
			continue;
		}
		if(drafts.contains(*it) || (released.contains(it.key()) && touches(*live, *it)))
		{
			return std::nullopt;
		}
	}
	if(target.all)
	{
		if(released.size() != saved.size() || !preview.changes.isEmpty())
		{
			return std::nullopt;
		}
		return check;
	}
	if(!hiddenTargets && (review.saved.status == "ready"_L1 || !previous.isEmpty()))
	{
		if(!sameOutside(*sent, *result, roots))
		{
			return std::nullopt;
		}
	}

	// Count by the actual markers at dispatch, falling back to S for absent rows.
	for(const auto& item : review.marks)
	{
		if(item.id)
		{
			if(item.path.isEmpty())
			{
				hidden.insert(*item.id);
			}
			else
			{
				hidden.remove(*item.id);
			}
		}
	}
	QStringList unexplained;
	for(const auto& id : preview.releaseIds)
	{
		if(previous.contains(id) || selected.contains(id) || hits(original, saved.value(id)))
		{
			continue;
		}
		check.extra.append(id);
		check.hidden += hidden.contains(id);
		if(!hits(groups, index.paths.value(id)))
		{
			unexplained.append(id);
		}
	}
	if(!unexplained.isEmpty() && !possibleExtras(index, *priorCut, *nextCut, *live, groups, unexplained,
	                                            hiddenTargets, target, m_baselineRoot))
	{
		return std::nullopt;
	}
	return check;
}

QCoro::Task<> ConfigEditorController::previewResetTask(QString file, QString expected, DraftState before, proto::ResetTarget target)
{
	ResetReview review{{}, file, expected, ++m_fetchSerial, m_mutationEpoch, m_draftSerial,
	                   std::move(before), std::move(target), *m_edits, m_knownPaths, m_changes, {}, {}};
	const QPointer<ConfigEditorController> self(this);
	const auto current = [this, self, epoch = review.epoch, serial = review.serial] {
		return self && epoch == m_mutationEpoch && serial == m_fetchSerial;
	};
	setLoading(true);
	if(!current())
	{
		co_return;
	}
	if(!currentReview(review))
	{
		setLoading(false);
		co_return;
	}
	auto result = co_await m_connection.backend().client().previewConfigReset(
		file, expected, review.before.rawText, review.before.releaseIds, review.target);
	if(!current())
	{
		co_return;
	}
	std::optional<ResetCheck> check;
	if(result && currentReview(review))
	{
		review.preview = std::move(*result);
		check = extraReleases(review);
	}
	if(!check)
	{
		const auto code = result || result.error().code == "config_commit_unknown"_L1 ? QString() : result.error().code;
		setErrorText(editError(code));
	}
	else
	{
		review.check = std::move(*check);
		if(!review.check.extra.isEmpty())
		{
			review.ticket = QUuid::createUuid().toString(QUuid::WithoutBraces);
			m_resetReview = std::move(review);
		}
		else
		{
			adoptReset(std::move(review));
		}
	}
	if(current())
	{
		setLoading(false);
	}
}

QVariantMap ConfigEditorController::resetReview() const
{
	if(!m_resetReview)
	{
		return {};
	}
	const auto& review = *m_resetReview;
	return {{u"ticket"_s, review.ticket}, {u"count"_s, int(review.check.extra.size())}, {u"hiddenCount"_s, review.check.hidden}};
}

void ConfigEditorController::clearReview()
{
	if(m_resetReview)
	{
		m_resetReview.reset();
		emit busyStateChanged();
	}
}

void ConfigEditorController::resolveResetReview(const QString& ticket, bool accept)
{
	if(!m_resetReview || ticket != m_resetReview->ticket)
	{
		return;
	}
	if(!accept)
	{
		clearReview();
		return;
	}
	const QPointer<ConfigEditorController> self(this);
	if(!currentReview(*m_resetReview) || extraReleases(*m_resetReview) != m_resetReview->check)
	{
		m_resetReview.reset();
		setErrorText(editError({}));
		if(self)
		{
			emit busyStateChanged();
		}
		return;
	}
	// Consume before notifying; keep operations locked while installing the new anchor and history.
	auto review = std::move(*m_resetReview);
	m_resetReview.reset();
	m_loading = true;
	const int epoch = review.epoch, serial = review.serial;
	adoptReset(std::move(review));
	if(self && epoch == m_mutationEpoch && serial == m_fetchSerial)
	{
		setLoading(false);
	}
}

void ConfigEditorController::adoptReset(ResetReview review)
{
	const auto& preview = review.preview;
	const auto parsed = ConfigJsonPatcher::parseJsonc(preview.rawText);
	const auto anchor = ConfigJsonPatcher::comparisonRoot(preview.rawText);
	if(!parsed || !anchor)
	{
		setErrorText(editError({}));
		return;
	}
	const auto mode = m_mode == "visual"_L1 && !visualRoundTripSafe(preview.rawText) ? u"json"_s : m_mode;
	DraftOrigins origins;
	// First conflict preview changes the upstream basis. Never infer C from E.
	if(m_anchor && editStatus() != "conflict"_L1)
	{
		const ConfigJsonPatcher previous(*m_anchor);
		for(const auto& change : preview.changes)
		{
			if(change.id || change.path.isEmpty())
			{
				continue;
			}
			if(m_origins.contains(change.path))
			{
				origins.insert(change.path, m_origins.value(change.path));
			}
			else if(std::none_of(m_anchorChanges.cbegin(), m_anchorChanges.cend(), [&](const auto& mark) {
				return isPrefix(mark.path, change.path) || isPrefix(change.path, mark.path);
			}))
			{
				origins.insert(change.path, previous.orderedValueAt(change.path));
			}
		}
	}
	const DraftState after{preview.rawText, preview.releaseIds, *anchor, preview.changes, std::move(origins), mode};
	m_knownPaths = std::move(review.check.next);
	m_redo.clear();
	m_undo.append(ResetStep{std::move(review.before), after});
	if(m_undo.size() > MaxResetSteps)
	{
		m_undo.removeFirst();
	}
	restoreDraft(after, parsed->orderedRoot());
}

void ConfigEditorController::restoreDraft(const DraftState& state, const OrderedJsonObject& root)
{
	const bool changedMode = m_mode != state.mode;
	const auto oldParseError = m_parseError;
	const auto oldError = m_errorText;
	const bool wasDirty = m_dirty;
	{
		// No observer may see a new anchor paired with old markers, history or dirty state.
		const QSignalBlocker blocker(this);
		m_mode = state.mode;
		m_rawText = state.rawText;
		m_releaseIds = state.releaseIds;
		m_anchor = state.anchor;
		m_origins = state.origins;
		m_anchorChanges = state.changes;
		setDraftSelection(state.start, state.end);
		m_patcher.setOrderedRoot(root);
		setParseError({});
		setErrorText({});
		++m_revision;
		updateDirty(m_rawText != m_baselineRawText);
		updateChanges(false);
	}

	// Direct connections may synchronously discard, reset, edit again or destroy us.
	const QPointer<ConfigEditorController> self(this);
	const auto current = [this, self, epoch = m_mutationEpoch, serial = m_fetchSerial, version = m_draftSerial] {
		return self && epoch == m_mutationEpoch && serial == m_fetchSerial && version == m_draftSerial;
	};
	if(oldParseError != m_parseError)
	{
		emit parseErrorChanged();
	}
	if(current() && oldError != m_errorText)
	{
		emit errorTextChanged();
	}
	if(current() && wasDirty != m_dirty)
	{
		emit dirtyChanged();
	}
	if(current())
	{
		emit draftEditsChanged();
	}
	if(current() && changedMode)
	{
		emit modeChanged();
	}
	if(current())
	{
		emit parsedChanged();
	}
	if(current())
	{
		emit rawTextChanged();
	}
	if(!current())
	{
		return;
	}
	emit draftReplaced(state.start, state.end);
}

void ConfigEditorController::undoReset(bool redo)
{
	auto& from = redo ? m_redo : m_undo;
	auto& to = redo ? m_undo : m_redo;
	if(isBusy() || !canEdit() || from.isEmpty() || !m_parseError.isEmpty())
	{
		return;
	}
	// Coalesce ordinary edits between two reset boundaries. Undo them separately
	// before crossing the reset; keep the exact edited state for redo, even if
	// the native text undo stack is cleared when replacing the document.
	const bool ordinary = !redo && (m_rawText != from.last().after.rawText || m_releaseIds != from.last().after.releaseIds);
	auto step = ordinary ? ResetStep{from.last().after, draft()} : from.last();
	const auto destination = redo ? step.after : step.before;
	const auto checked = ConfigJsonPatcher::parseJsonc(destination.rawText);
	if(!checked || !ConfigJsonPatcher::comparisonRoot(destination.rawText))
	{
		return;
	}
	if(!ordinary)
	{
		from.removeLast();
	}
	to.append(std::move(step));
	if(to.size() > MaxResetSteps)
	{
		to.removeFirst();
	}
	restoreDraft(destination, checked->orderedRoot());
}

} // namespace refgui::workspace
