"""Schema extraction and drift detection for SWG-Source-lineage galaxies."""

SCHEMA_VERSION = 2


class ProfileError(Exception):
    """The input cannot be turned into, or read as, a trustworthy profile."""
