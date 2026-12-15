---
title: A synthetic document
theme: book
footnotes: chapter
bibliography:
  first: A reference cited in an endnote.
  second:
    text: A reference cited in the chapter.
    author: Example
glossary:
  alloy:
    term: Alloy
    definition: A synthetic definition.
timeline-group: decade
timeline:
  launch:
    date: 2020-05
    label: Launch
    description: A synthetic event.
---

::: cover
:::

<!-- ignored -->

# First {#chap-a}

Text[^sample] then [+@second]. A [>launch] and an *emphasis*, then 32%, then $x^2$.

[^sample]: Note with [@first] and [~alloy].

```python {run continue export=sample.py caption="Example"}
print("sample")
```

# Second {#chap-b .unlisted}

Text[^sample], again. See @chap-a.
