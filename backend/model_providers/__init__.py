"""VARIANT-1 model-provider plugin surface."""

from .base import ProviderProfile
from .credentials import CredentialLease, CredentialPoolStore
from .errors import ProviderRequestError
from .registry import ProviderRegistry, default_registry

RETIRED_GOOGLE_OAUTH_PROVIDERS = ("google-antigravity", "gemini-oauth")

__all__ = [
    "RETIRED_GOOGLE_OAUTH_PROVIDERS",
    "CredentialLease", "CredentialPoolStore", "ProviderProfile",
    "ProviderRegistry", "ProviderRequestError", "default_registry",
]
