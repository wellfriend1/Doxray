-- The OCR paid lane as one owner function (QF-3022).
-- Wellfriend OCR (crate wf-ocr) reads no table outside OCR (architecture
-- section 2.4); it asks this function whether a person rides the paid lane
-- (300 page tasks a minute and no free-tier daily AI cost cap) instead of the
-- free lane (10 a minute). A person "who never paid" is one with no payment of
-- any kind. The function exposes one boolean: an OCR plan, top-up or bonus
-- bucket; any paid platform order; an active paid subscription; active
-- membership of an organisation with an active Team plan; or the private
-- Admin owner, the one supreme account (QF-2970).
CREATE OR REPLACE FUNCTION wellfriend_ocr_paid_lane(p_user_id TEXT)
RETURNS BOOLEAN
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
  SELECT EXISTS (SELECT 1 FROM public."OcrPageBucket" b WHERE b."userId" = p_user_id AND b.source IN ('plan', 'topup', 'topup_bonus'))
      OR EXISTS (SELECT 1 FROM public."PaymentOrder" po WHERE po."userId" = p_user_id AND po.status = 'paid')
      OR EXISTS (SELECT 1 FROM public."BillingSubscription" bs WHERE bs."userId" = p_user_id AND bs.status = 'active' AND bs."amountMinor" > 0)
      OR EXISTS (SELECT 1 FROM public."Membership" m
                   JOIN public."OrganisationTeamPlan" tp ON tp."organisationId" = m."organisationId" AND tp.status = 'active'
                  WHERE m."userId" = p_user_id AND m.status = 'active')
      OR EXISTS (SELECT 1 FROM public."User" u WHERE u.id = p_user_id AND u.role = 'owner' AND lower(u.email) = lower('demisuga01@gmail.com'));
$$;

REVOKE ALL ON FUNCTION wellfriend_ocr_paid_lane(TEXT) FROM PUBLIC;

DO $$
DECLARE
  grantee TEXT;
BEGIN
  FOREACH grantee IN ARRAY ARRAY['wellfriend_runtime', 'wellfriend_worker'] LOOP
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = grantee) THEN
      EXECUTE format('GRANT EXECUTE ON FUNCTION wellfriend_ocr_paid_lane(TEXT) TO %I', grantee);
    END IF;
  END LOOP;
END $$;
