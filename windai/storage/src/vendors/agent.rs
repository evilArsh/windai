use crate::db::DbDriver;
use crate::error::Result;
use crate::utils::{ensure_affected, now_ts};
use crate::{AgentInstance, ChildStateRow, LlmOutcomeRow, SpawnCall, Storage};
use sqlx::QueryBuilder;
use wind_wire::{AgentMode, AgentRole};

impl Storage {
    pub async fn get_instance_by_id(&self, instance_id: i64) -> Result<Option<AgentInstance>> {
        let instance = self
            .executor
            .fetch_optional(
                sqlx::query_as::<_, AgentInstance>(
                    "SELECT id, parent_id, topic_id, role, mode, phase, created_at
                    FROM agent_instances
                    WHERE id = ?",
                )
                .bind(instance_id),
            )
            .await?;
        Ok(instance)
    }

    /// 创建 agent 节点
    pub async fn create_node(
        &self,
        topic_id: i64,
        parent_id: Option<i64>,
        role: AgentRole,
        detached: bool,
        phase: &str,
    ) -> Result<i64> {
        let id = self
            .executor
            .fetch_one_scalar(
                sqlx::query_scalar::<_, i64>(
                    "INSERT INTO agent_instances
                        (parent_id, topic_id, role, mode, phase, created_at)
                    VALUES (?, ?, ?, ?, ?, ?)
                    RETURNING id",
                )
                .bind(parent_id)
                .bind(topic_id)
                .bind(role.as_ref())
                .bind(if detached { "background" } else { "sync" })
                .bind(phase)
                .bind(now_ts()),
            )
            .await?;
        Ok(id)
    }

    pub async fn update_instance_phase(&self, instance_id: i64, phase: &str) -> Result<()> {
        let result = self
            .executor
            .execute(
                sqlx::query(
                    "UPDATE agent_instances
                    SET phase = ?
                    WHERE id = ?",
                )
                .bind(phase)
                .bind(instance_id),
            )
            .await?;
        ensure_affected(result)
    }

    /// 写一次 LLM 运行的结果
    pub async fn record_llm_outcome(
        &self,
        instance_id: i64,
        message_id: Option<i64>,
        error: Option<&str>,
    ) -> Result<()> {
        self.executor
            .execute(
                sqlx::query(
                    "INSERT INTO llm_outcomes (instance_id, message_id, error, updated_at)
                    VALUES (?, ?, ?, ?)
                    ON CONFLICT(instance_id) DO UPDATE SET
                        message_id = excluded.message_id,
                        error = excluded.error,
                        updated_at = excluded.updated_at",
                )
                .bind(instance_id)
                .bind(message_id)
                .bind(error)
                .bind(now_ts()),
            )
            .await?;
        Ok(())
    }

    pub async fn get_llm_outcome(&self, instance_id: i64) -> Result<Option<LlmOutcomeRow>> {
        self.executor
            .fetch_optional(
                sqlx::query_as::<_, LlmOutcomeRow>(
                    "SELECT instance_id, message_id, error
                    FROM llm_outcomes
                    WHERE instance_id = ?",
                )
                .bind(instance_id),
            )
            .await
    }

    pub async fn list_llm_outcomes(&self, topic_id: i64) -> Result<Vec<LlmOutcomeRow>> {
        self.executor
            .fetch_all(
                sqlx::query_as::<_, LlmOutcomeRow>(
                    "SELECT o.instance_id, o.message_id, o.error
                    FROM llm_outcomes o
                    JOIN agent_instances i ON i.id = o.instance_id
                    WHERE i.topic_id = ?
                    ORDER BY o.instance_id",
                )
                .bind(topic_id),
            )
            .await
    }

    /// 写一行派生调用的配对
    ///
    /// 一行 = 父实例的一次 tool_call id 及其 spawn 出的子实例。
    ///
    /// 子实例的运行结果是父实例 tool_call 结果
    ///
    /// 父实例唤醒时按 (parent_id, call_id) 取 child_id，用它回补 tool_result；
    /// 后台子实例终止时按 child_id 取 parent_id，用它把结果写入父实例的待消费队列，
    /// 同事务写 result_delivered_at。该列为空即未交付，重复的终止事件不会再投递。
    pub async fn create_edge(&self, parent_id: i64, edge_ref: &str, child_id: i64) -> Result<()> {
        self.executor
            .execute(
                sqlx::query(
                    "INSERT INTO spawn_calls
                        (parent_id, call_id, child_id, created_at)
                    VALUES (?, ?, ?, ?)",
                )
                .bind(parent_id)
                .bind(edge_ref)
                .bind(child_id)
                .bind(now_ts()),
            )
            .await?;
        Ok(())
    }

    /// 按调用标识读取子实例状态与收尾回复
    pub async fn list_child_states(
        &self,
        parent_id: i64,
        call_ids: &[&str],
    ) -> Result<Vec<ChildStateRow>> {
        if call_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut query = QueryBuilder::<DbDriver>::new(
            "SELECT s.call_id,
                    i.id AS child_id,
                    i.mode,
                    i.phase,
                    b.content AS reply_part
            FROM spawn_calls s
            JOIN agent_instances i ON i.id = s.child_id
            LEFT JOIN llm_outcomes o ON o.instance_id = i.id
            LEFT JOIN block b
                ON b.message_id = o.message_id
                AND b.kind = 'text'
            WHERE s.parent_id = ",
        );
        query.push_bind(parent_id);
        query.push(" AND s.call_id IN (");
        {
            let mut separated = query.separated(", ");
            for call_id in call_ids {
                separated.push_bind(*call_id);
            }
        }
        query.push(") ORDER BY s.call_id, b.seq");
        let rows = self.executor.fetch_all(query.build_query_as()).await?;
        Ok(rows)
    }
}

impl Storage {
    pub async fn list_instances_by_topic(&self, topic_id: i64) -> Result<Vec<AgentInstance>> {
        self.executor
            .fetch_all(
                sqlx::query_as::<_, AgentInstance>(
                    "SELECT id, parent_id, topic_id, role, mode, phase, created_at
             FROM agent_instances WHERE topic_id = ? ORDER BY id",
                )
                .bind(topic_id),
            )
            .await
    }

    pub async fn ensure_main(&self, topic_id: i64, mode: AgentMode) -> Result<i64> {
        self.executor
            .fetch_one_scalar(
                sqlx::query_scalar::<_, i64>(
                    "INSERT INTO agent_instances (topic_id, role, mode, phase, created_at)
             VALUES (?, 'main', ?, 'running', ?)
             ON CONFLICT (topic_id) WHERE role = 'main'
             DO UPDATE SET phase = agent_instances.phase RETURNING id",
                )
                .bind(topic_id)
                .bind(mode.as_ref())
                .bind(now_ts()),
            )
            .await
    }

    pub async fn spawn_call_of_child(&self, child_id: i64) -> Result<Option<SpawnCall>> {
        self.executor
            .fetch_optional(
                sqlx::query_as::<_, SpawnCall>(
                    "SELECT parent_id, call_id, child_id, created_at, result_delivered_at
             FROM spawn_calls WHERE child_id = ?",
                )
                .bind(child_id),
            )
            .await
    }

    pub async fn claim_result_delivery(&self, child_id: i64) -> Result<Option<i64>> {
        let row: Option<(i64,)> = self
            .executor
            .fetch_optional(
                sqlx::query_as(
                    "UPDATE spawn_calls SET result_delivered_at = ?
             WHERE child_id = ? AND result_delivered_at IS NULL RETURNING child_id",
                )
                .bind(now_ts())
                .bind(child_id),
            )
            .await?;
        Ok(row.map(|(id,)| id))
    }
}
