"""Explicit opt-in to Sign in with ChatGPT. No Codex credential reuse."""
import os

from .openai_responses import OpenAIResponses


class PlanProvider(OpenAIResponses):
    plan = True


def create(model, config):
    if os.environ.get("FREEFALL_CHATGPT_PLAN") != "1":
        raise PermissionError("Choose ChatGPT in WinDive first")
    return PlanProvider(model)
