"""Release checklist helpers."""


def format_steps(steps):
    return [f"{index}. {step}" for index, step in enumerate(steps, start=1)]
