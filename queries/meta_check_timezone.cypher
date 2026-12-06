// Fails (a Relate type error) unless Relate knows the IANA zone $timezone. Run by schema::apply
// before a store records its timezone, because jiff accepts names Relate rejects (`Factory`,
// `posixrules`), and every answer computes its day in Relate with Meta.timezone.
RETURN toString(date(datetime({datetime: datetime('2000-01-01T00:00:00Z'),
                               timezone: $timezone}))) AS day
