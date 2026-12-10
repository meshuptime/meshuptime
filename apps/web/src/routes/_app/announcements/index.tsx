import { createFileRoute } from '@tanstack/react-router'
import { AnnouncementsPage } from '@/features/announcements/announcements-page'
import { validateAnnouncementSearch } from '@/features/announcements/search'

export const Route = createFileRoute('/_app/announcements/')({
  validateSearch: validateAnnouncementSearch,
  component: AnnouncementsPage,
})
