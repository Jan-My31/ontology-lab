import * as UI from '@objectstack/spec/ui';

/**
 * Order Views
 */
const orderViews: UI.View = {
  // A views container is registered under the object it binds to: `object`
  // is its identity, so it declares no `name` or `label` of its own. The
  // label people see is the list view's, below.
  object: 'order_lab_order',
  list: {
    label: 'All Orders',
    type: 'grid',
    columns: [
      { field: 'name' },
      { field: 'customer' },
      { field: 'product' },
      { field: 'quantity' },
      { field: 'promised_date' },
      { field: 'status' },
      { field: 'risk' },
      { field: 'days_left' },
    ],
    sort: [{ field: 'name', order: 'asc' }],
    pagination: { pageSize: 25 },
  },
};

export default orderViews;
