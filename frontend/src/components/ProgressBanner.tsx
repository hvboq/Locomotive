import { AlertCircle, Loader2, RotateCcw, Square } from 'lucide-react';

interface ProgressBannerProps {
  isStreaming: boolean;
  completed: number;
  total: number;
  statusMessage: string | null;
  isRateLimited: boolean;
  incompleteCount: number;
  onCancel: () => void;
  onRetryPending: () => void;
}

export function ProgressBanner({
  isStreaming,
  completed,
  total,
  statusMessage,
  isRateLimited,
  incompleteCount,
  onCancel,
  onRetryPending,
}: ProgressBannerProps) {
  if (!isStreaming && incompleteCount === 0 && !statusMessage) {
    return null;
  }

  const percent = total > 0 ? Math.min(100, Math.round((completed / total) * 100)) : 0;

  return (
    <div
      className={`rounded-2xl border p-4 ${
        isRateLimited
          ? 'border-amber-500/35 bg-amber-500/10'
          : 'border-sky-500/25 bg-slate-900/85'
      }`}
    >
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <div className="flex items-center gap-3">
          {isStreaming ? (
            <Loader2 className="h-5 w-5 shrink-0 animate-spin text-sky-400" />
          ) : (
            <AlertCircle className="h-5 w-5 shrink-0 text-amber-400" />
          )}
          <div>
            <p className="text-sm font-semibold text-slate-100">
              {statusMessage ??
                (isStreaming
                  ? `Steam Store에서 메타크리틱 점수를 조회하고 있습니다 (${completed}/${total})`
                  : `미조회 또는 재시도가 필요한 게임이 ${incompleteCount}개 남아 있습니다.`)}
            </p>
            <p className="mt-0.5 text-xs text-slate-400">
              조회 완료된 게임은 SQLite 로컬 캐시에 저장되어 다음부터 즉시 표시됩니다.
            </p>
          </div>
        </div>

        <div className="flex items-center gap-2">
          {isStreaming ? (
            <button
              type="button"
              onClick={onCancel}
              className="inline-flex items-center gap-1.5 rounded-xl border border-slate-700 bg-slate-800 px-3 py-1.5 text-xs font-semibold text-slate-200 transition hover:bg-slate-700"
            >
              <Square className="h-3 w-3 fill-current" />
              중단
            </button>
          ) : (
            incompleteCount > 0 && (
              <button
                type="button"
                onClick={onRetryPending}
                className="inline-flex items-center gap-1.5 rounded-xl bg-sky-500 px-3.5 py-1.5 text-xs font-bold text-slate-950 transition hover:bg-sky-400"
              >
                <RotateCcw className="h-3.5 w-3.5" />
                미조회 항목 다시 조회 ({incompleteCount})
              </button>
            )
          )}
        </div>
      </div>

      {isStreaming && total > 0 && (
        <div className="mt-3">
          <div className="h-2 w-full overflow-hidden rounded-full bg-slate-800">
            <div
              className="h-full rounded-full bg-gradient-to-r from-sky-500 to-emerald-400 transition-all duration-300"
              style={{ width: `${percent}%` }}
            />
          </div>
          <div className="mt-1.5 flex justify-between text-[11px] text-slate-400">
            <span>진행률 {percent}%</span>
            <span>
              {completed} / {total}
            </span>
          </div>
        </div>
      )}
    </div>
  );
}
