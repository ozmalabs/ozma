"""Experimental, provider-neutral network IR contracts (N1; not a stable API)."""

from .model import (
    Evidence, EvidenceStatus, Extension, InterfaceRef, OperationResult,
    OperationStatus, Residual, validate_snapshot,
)

__all__ = [
    "Evidence", "EvidenceStatus", "Extension", "InterfaceRef",
    "OperationResult", "OperationStatus", "Residual", "validate_snapshot",
]
