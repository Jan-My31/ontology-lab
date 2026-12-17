import * as UI from '@objectstack/spec/ui';

/**
 * Action Receipt Views — the execution ledger list.
 *
 * Sorted by request key so a retry and its original sit next to each other,
 * and the status column is first after the key: the question this list
 * answers is "did this request run, and was it rolled back".
 */
const actionReceiptViews: UI.View = {
  object: 'order_lab_action_receipt',
  list: {
    label: '执行回执',
    type: 'grid',
    columns: [
      { field: 'request_key' },
      { field: 'status' },
      { field: 'action_name' },
      { field: 'order_name' },
      { field: 'order_ref' },
      { field: 'before_date' },
      { field: 'after_date' },
      { field: 'external_ref' },
      { field: 'attempt' },
      { field: 'compensated_at' },
    ],
    sort: [{ field: 'request_key', order: 'desc' }],
    pagination: { pageSize: 25 },
  },
};

export default actionReceiptViews;
