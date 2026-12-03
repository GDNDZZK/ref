#pragma once

#include <QObject>
#include <QQuickItem>
#include <QtQmlIntegration>

// Exposes QQuickItem::stackBefore() to QML so SmoothScroller can sit behind target.contentItem
// while staying ahead of target (Flickable::wheelEvent) in reverse-paint pointer delivery order.
class ItemStackOrder : public QObject
{
	Q_OBJECT
	QML_ELEMENT
	QML_SINGLETON

public:
	Q_INVOKABLE void stackBefore(QQuickItem* item, QQuickItem* sibling) const
	{
		if(item != nullptr && sibling != nullptr && item != sibling
		   && item->parentItem() != nullptr && item->parentItem() == sibling->parentItem())
		{
			item->stackBefore(sibling);
		}
	}
};
