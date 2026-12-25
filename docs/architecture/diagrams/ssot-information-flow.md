# SSOT Architecture Information Flow

```mermaid
graph TD
    subgraph "Requirements"
        USECASES["docs/use-cases/*.md<br/>(Use Cases)<br/>━━━━━━━━━━━━━━━━<br/>User scenarios and goals<br/>Drives what designs must cover"]
    end

    subgraph "Canonical Source"
        DESIGNS["docs/architecture/designs/<design-name>/design.md<br/>(Design Documents)<br/>━━━━━━━━━━━━━━━━<br/>Complete technical specs<br/>Wire formats, schemas, parameters<br/>Security analysis, trade-offs"]
    end

    subgraph "AI Agent Layer"
        RULES[".claude/rules/*.md<br/>(AI Agent Rules)<br/>━━━━━━━━━━━━━━━━<br/>Brief constraint summaries<br/>References to design docs<br/>Path-specific guidance"]
    end

    subgraph "Reference-Based"
        ROADMAP["docs/roadmap.md<br/>(Implementation Logistics)<br/>━━━━━━━━━━━━━━━━<br/>Phase dependencies<br/>Test criteria<br/>ADR deliverables<br/>References to designs"]

        CLAUDE["CLAUDE.md<br/>(High-Level Charter)<br/>━━━━━━━━━━━━━━━━<br/>Core principles<br/>Tech stack names<br/>Hard constraints<br/>References to designs"]
    end

    USECASES -->|"drives coverage of"| DESIGNS
    DESIGNS -.->|"references"| USECASES
    DESIGNS -->|"Summarized in"| RULES
    DESIGNS -.->|"References<br/>with logistics"| ROADMAP
    DESIGNS -.->|"Informs<br/>high-level"| CLAUDE

    classDef requirements fill:#0891b2,stroke:#0e7490,color:#fff
    classDef canonical fill:#4CAF50,stroke:#2E7D32,color:#fff
    classDef agent fill:#FF9800,stroke:#E65100,color:#fff
    classDef reference fill:#9C27B0,stroke:#6A1B9A,color:#fff

    class USECASES requirements
    class DESIGNS canonical
    class RULES agent
    class ROADMAP,CLAUDE reference
```

## Legend

- **Requirements** (Teal): User scenarios that drive what the system must cover.
- **Canonical Source** (Green): Authoritative technical specifications. Edit here first.
- **AI Agent Layer** (Orange): Brief summaries that reference canonical sources.
- **Reference-Based** (Purple): High-level documents that reference designs, not duplicate them.

## Information Flow

1. **Use Cases → Design**: Use cases define what scenarios designs must address
2. **Design → Use Cases**: Design docs reference the use cases they implement (traceability)
3. **Design → Rules**: Rule files summarize constraints and reference design docs for details
4. **Design → Reference**: Roadmap and CLAUDE.md reference designs for details

## Key Principle

**Design documents are the single source of truth**. Use cases define *what* must be covered; design docs define *how*. AI agents read rule summaries for quick context, then consult design docs for authoritative details. When parameters change:

1. Update the design document
2. Update rule summary if needed
