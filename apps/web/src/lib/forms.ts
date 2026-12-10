import type { FieldValues, Path, UseFormReturn } from 'react-hook-form'
import type { ApiError, FieldError } from '@/api/errors'

/**
 * Puts each server field error on the matching form field (after optional renaming through
 * `fieldMap`). Returns the entries that matched no registered field, for a form-level notice.
 */
export function applyFieldErrors<T extends FieldValues>(
  form: UseFormReturn<T>,
  err: ApiError,
  fieldMap: Record<string, string> = {},
): FieldError[] {
  const values = form.getValues() as Record<string, unknown>
  const unmatched: FieldError[] = []
  for (const fe of err.fieldErrors) {
    const path = fieldMap[fe.field] ?? fe.field
    if (hasPath(values, path)) {
      form.setError(path as Path<T>, { type: 'server', message: fe.message })
    } else {
      unmatched.push(fe)
    }
  }
  return unmatched
}

export function hasPath(values: Record<string, unknown>, path: string): boolean {
  let cur: unknown = values
  for (const part of path.split('.')) {
    if (typeof cur !== 'object' || cur === null || !(part in cur)) return false
    cur = (cur as Record<string, unknown>)[part]
  }
  return true
}
