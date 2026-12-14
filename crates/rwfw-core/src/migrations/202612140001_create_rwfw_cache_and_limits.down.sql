SET LOCAL lock_timeout = '5s';
ALTER TABLE public.rwfw_jobs DROP COLUMN IF EXISTS waits;
DROP TABLE IF EXISTS public.rwfw_budget_reservations;
DROP TABLE IF EXISTS public.rwfw_budget_spend;
DROP TABLE IF EXISTS public.rwfw_budget_slots;
DROP TABLE IF EXISTS public.rwfw_budgets;
DROP TABLE IF EXISTS public.rwfw_rate_limits;
DROP TABLE IF EXISTS public.rwfw_cache;
