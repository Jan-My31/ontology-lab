export interface SessionUser {
  id: string;
  name: string;
  email: string;
}

export interface Order {
  id: string;
  name: string;
  customer?: string | null;
  product?: string | null;
  quantity?: number | null;
  promised_date?: string | null;
  status?: string | null;
  risk?: string | null;
  days_left?: number | null;
  change_reason?: string | null;
  last_request_key?: string | null;
  requested_date?: string | null;
  delivery_approval?: string | null;
}

export interface Receipt {
  id: string;
  request_key: string;
  action_name?: string | null;
  order_ref?: string | null;
  order_name?: string | null;
  status?: string | null;
  before_date?: string | null;
  after_date?: string | null;
  change_reason?: string | null;
  external_ref?: string | null;
  result?: string | null;
  error?: string | null;
  attempt?: number | null;
  compensated_at?: string | null;
  compensation_reason?: string | null;
  created_at?: string | null;
}

export interface ProductionPlan {
  id: string;
  name: string;
  order?: string | null;
  production_line?: string | null;
  planned_finish?: string | null;
  quantity?: number | null;
  status?: string | null;
}

export interface NamedRecord {
  id: string;
  name: string;
}

/** 审批请求在发起时对订单做的快照，用于还原「当时申请了什么」 */
export interface ApprovalPayload {
  name?: string | null;
  promised_date?: string | null;
  requested_date?: string | null;
  change_reason?: string | null;
}

export interface ApprovalRequest {
  id: string;
  process_name?: string | null;
  object_name?: string | null;
  record_id?: string | null;
  status?: string | null;
  current_step?: string | null;
  submitter_id?: string | null;
  created_at?: string | null;
  payload?: ApprovalPayload | null;
}
