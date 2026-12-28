#pragma once

#include <QByteArray>
#include <QCryptographicHash>
#include <QString>
#include <QVariantMap>

namespace refgui::session
{

constexpr qsizetype MaxPreviewBytes = 20 * 1024 * 1024;

inline QString previewPart(const QString& messageId, qsizetype partIndex)
{
	return messageId + QStringLiteral(":m") + QString::number(partIndex);
}

inline QString previewId(const QString& messageId, int partIndex, const QString& src)
{
	const QByteArray digest = QCryptographicHash::hash(src.toUtf8(), QCryptographicHash::Sha256).toHex();
	return previewPart(messageId, partIndex) + u':' + QString::fromLatin1(digest);
}

struct InlineImageAnchor;
QString previewId(const QString& messageId, int partIndex, const InlineImageAnchor& anchor);

inline QVariantMap previewPicture(const QVariantMap& context, const QString& id, const QString& name, int cell, qsizetype occurrence)
{
	using namespace Qt::StringLiterals;
	const int segment = context.value(u"segment"_s).toInt();
	const QString token = id + u":%1:%2:%3"_s.arg(segment).arg(cell).arg(occurrence);
	return {{u"token"_s, token}, {u"id"_s, id}, {u"name"_s, name}, {u"preview"_s, true},
	        {u"segment"_s, segment}, {u"cell"_s, cell}, {u"revision"_s, context.value(u"revision"_s)},
	        {u"size"_s, 0}, {u"mime"_s, QString()}};
}

// The other GetImage namespaces use a numeric part or 'g' before the final colon.
inline bool isPreviewId(const QString& id)
{
	return id.section(u':', -2, -2).startsWith(u'm');
}

inline QByteArray previewFormat(const QByteArray& bytes)
{
	if(bytes.startsWith("\x89PNG\r\n\x1a\n"))
	{
		return "png";
	}
	if(bytes.startsWith("\xff\xd8\xff"))
	{
		return "jpeg";
	}
	if(bytes.startsWith("GIF87a") || bytes.startsWith("GIF89a"))
	{
		return "gif";
	}
	if(bytes.startsWith("RIFF") && QByteArrayView(bytes).mid(8, 4) == "WEBP")
	{
		return "webp";
	}
	return {};
}

} // namespace refgui::session
