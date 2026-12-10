#include "composer/attachment_model.h"

#include <QByteArray>
#include <QSet>
#include <QVariantMap>

#include <algorithm>

using namespace Qt::StringLiterals;

namespace refgui::composer
{
namespace
{

qint64 decodedImageSize(const QString& base64)
{
	const qsizetype len = base64.size();
	if(len == 0)
	{
		return 0;
	}
	if((len % 4) == 0)
	{
		qsizetype padding = 0;
		if(base64.endsWith(u"=="))
		{
			padding = 2;
		}
		else if(base64.endsWith(u'='))
		{
			padding = 1;
		}
		return std::max<qint64>(0, (static_cast<qint64>(len) / 4) * 3 - padding);
	}
	return static_cast<qint64>(QByteArray::fromBase64(base64.toLatin1()).size());
}

QString dataUrlFor(const proto::NamedImage& image)
{
	return QStringLiteral("data:%1;base64,%2").arg(image.mime, image.data);
}

} // namespace

AttachmentModel::AttachmentModel(QObject* parent)
	: QAbstractListModel(parent)
{
}

void AttachmentModel::setAttachments(const QList<compose::PromptDraft::Attachment>& attachments)
{
	QSet<QString> tokens;
	for(const auto& attachment : attachments)
	{
		tokens.insert(attachment.token);
	}
	// A token always stands for the same image, so rows only come and go. Those that left
	// first, so that the view can animate each of them out.
	for(qsizetype row = m_attachments.size() - 1; row >= 0; --row)
	{
		if(!tokens.contains(m_attachments[row].token))
		{
			beginRemoveRows({}, static_cast<int>(row), static_cast<int>(row));
			m_attachments.removeAt(row);
			endRemoveRows();
		}
	}
	for(qsizetype row = 0; row < attachments.size(); ++row)
	{
		if(row >= m_attachments.size() || m_attachments[row].token != attachments[row].token)
		{
			beginInsertRows({}, static_cast<int>(row), static_cast<int>(row));
			m_attachments.insert(row, attachments[row]);
			endInsertRows();
		}
	}
}

int AttachmentModel::rowCount(const QModelIndex& parent) const
{
	return parent.isValid() ? 0 : static_cast<int>(m_attachments.size());
}

QVariant AttachmentModel::data(const QModelIndex& index, int role) const
{
	if(!index.isValid() || index.row() >= m_attachments.size())
	{
		return {};
	}
	const auto& attachment = m_attachments[index.row()];
	switch(role)
	{
	case TokenRole:
		return attachment.token;
	case NameRole:
		return attachment.image.name.value_or(attachment.token);
	case SourceRole:
		return dataUrlFor(attachment.image);
	case SizeRole:
		return decodedImageSize(attachment.image.data);
	default:
		return {};
	}
}

QVariantList AttachmentModel::lightboxItems() const
{
	QVariantList items;
	items.reserve(m_attachments.size());
	for(const auto& attachment : m_attachments)
	{
		items.append(QVariantMap{
			{u"sourceUrl"_s, dataUrlFor(attachment.image)},
			{u"name"_s, attachment.image.name.value_or(attachment.token)},
			{u"size"_s, decodedImageSize(attachment.image.data)},
			{u"token"_s, attachment.token},
		});
	}
	return items;
}

QHash<int, QByteArray> AttachmentModel::roleNames() const
{
	return {{TokenRole, "token"}, {NameRole, "name"}, {SourceRole, "source"}, {SizeRole, "size"}};
}

} // namespace refgui::composer
