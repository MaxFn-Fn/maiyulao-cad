import { useI18n } from '../../i18n/useI18n'
import { errorText } from '../../lib/api'

/** What went wrong, and when a limit ends. */
export function ProblemText({ problem, resetsAt }: { problem: unknown; resetsAt?: number }) {
  const { t, language } = useI18n()
  const time = resetsAt && new Date(resetsAt).toLocaleString(language, { weekday: 'short', hour: 'numeric', minute: '2-digit' })
  return <>{errorText(problem, t)}{time && ` ${t.ask.resets(time)}`}</>
}
