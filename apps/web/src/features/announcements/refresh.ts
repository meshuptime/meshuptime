import type { QueryClient } from '@tanstack/react-query'

/**
 * The one place that refreshes every announcement view: lists, details, the summary and a status page's section all live
 * under the `announcements` key prefix. Every mutation calls this, a status page's deletion does (its announcements gain
 * `page-missing` problems), and live events will. Kept free of other imports so any feature can use it.
 */
export const refreshAnnouncementViews = (qc: QueryClient) => qc.invalidateQueries({ queryKey: ['announcements'] })
