import type { MetacriticStatus } from '../types';

interface PriceTagProps {
  isFree: boolean | null;
  priceFormatted: string | null;
  priceInitialFormatted: string | null;
  discountPercent: number | null;
  status: MetacriticStatus;
}

export function PriceTag({
  isFree,
  priceFormatted,
  priceInitialFormatted,
  discountPercent,
  status,
}: PriceTagProps) {
  if (status === 'pending' && priceFormatted === null && isFree === null) {
    return (
      <span className="inline-flex items-center rounded-md border border-slate-800 bg-slate-950/70 px-2 py-0.5 text-[11px] text-slate-500">
        가격 조회중
      </span>
    );
  }

  if (isFree) {
    return (
      <span className="inline-flex items-center rounded-md border border-sky-500/35 bg-sky-500/15 px-2 py-0.5 text-[11px] font-bold text-sky-300">
        무료
      </span>
    );
  }

  if (!priceFormatted) {
    return (
      <span className="inline-flex items-center rounded-md border border-slate-800 bg-slate-950/60 px-2 py-0.5 text-[11px] text-slate-500">
        가격 정보 없음
      </span>
    );
  }

  const hasDiscount = (discountPercent ?? 0) > 0;

  return (
    <span className="inline-flex flex-wrap items-center gap-1.5">
      {hasDiscount && (
        <span className="rounded bg-emerald-500/20 px-1.5 py-0.5 text-[11px] font-extrabold text-emerald-300">
          -{discountPercent}%
        </span>
      )}
      {hasDiscount && priceInitialFormatted && (
        <span className="text-[11px] text-slate-500 line-through">
          {priceInitialFormatted}
        </span>
      )}
      <span className="rounded-md border border-slate-700/80 bg-slate-950/90 px-2 py-0.5 text-xs font-bold text-slate-100">
        {priceFormatted}
      </span>
    </span>
  );
}
