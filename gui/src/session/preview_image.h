#pragma once

#include <QByteArray>
#include <QCryptographicHash>
#include <QString>

namespace refgui::session
{

constexpr qsizetype MaxPreviewBytes = 20 * 1024 * 1024;

inline QString previewId(const QString& messageId, int partIndex, const QString& src)
{
	const QByteArray digest = QCryptographicHash::hash(src.toUtf8(), QCryptographicHash::Sha256).toHex();
	return messageId + QStringLiteral(":m") + QString::number(partIndex) + u':' + QString::fromLatin1(digest);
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
