#pragma once

#include <QQuickItem>
#include <QQuickWindow>

// Include the chat, horizontal table and split-view scroll areas.
inline QRectF previewVisibleRect(const QQuickItem* item)
{
	const QQuickWindow* window = item->window();
	if(!item->isVisible() || !window || !window->isVisible() || !window->isExposed() || window->visibility() == QWindow::Minimized)
	{
		return {};
	}
	QRectF rect(QPointF(), QSizeF(window->size()));
	for(const QQuickItem* parent = item; parent; parent = parent->parentItem())
	{
		if(parent->opacity() <= 0)
		{
			return {};
		}
		if(parent == item || parent->clip())
		{
			rect = rect.intersected(parent->mapRectToScene(parent->boundingRect()));
		}
	}
	return item->mapRectFromScene(rect);
}
