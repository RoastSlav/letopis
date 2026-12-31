"""Letopis memory provider plugin for Hermes."""

from .provider import LetopisProvider


def register(ctx):
    ctx.register_memory_provider(LetopisProvider())
